//! The updater flow behind the General page card: the busy gate and the hand-off of the relaunch to `main`.
//! The card always shows `Handle::state()` as read on the UI thread; workers never post a result, so a late worker can
//! not paint over a newer state, and `Handle` runs one worker at a time.

use crate::app::settings::UpdateKeys;
use crate::platform::paths;
use crate::update::card::{card_model, CardModel};
use crate::update::flow::{self, Handle, SystemClock, ThreadSleeper, UpdateState};
use crate::update::{self as up, version, CurlDownloader, Downloader, FileInstaller, GithubSource, Installer, MinisignVerifier, ReleaseSource, Relauncher, Verifier};
use chrono::{DateTime, Utc};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Every start path (REC, F12, meeting, agent start, export, agent jobs) refuses with this while an update installs.
pub const UPDATING: &str = "An update is being installed; the app restarts in a moment"; // tr
/// Left for the next start when the updated app could not be started.
pub const RESTART_FAILED: &str = "Updated; restart failed, start the app manually"; // tr
/// `.old` from the last update is kept until this run has been up for a while: `.old`, `.new` and `.part` from earlier
/// runs go only after this delay (and only when `Updater::may_cleanup`), so a broken new version that dies at start
/// still leaves `.old` to rename back.
pub const CLEANUP_DELAY: Duration = Duration::from_secs(10);
const SHUTDOWN_WAIT: Duration = Duration::from_secs(2);

pub type Spawn = fn(Box<dyn FnOnce() + Send>) -> Result<(), String>;

#[derive(Clone)]
pub struct Deps {
    pub source: Arc<dyn ReleaseSource>,
    pub dl: Arc<dyn Downloader>,
    pub verifier: Arc<dyn Verifier>,
    pub installer: Arc<dyn Installer>,
    pub exe: PathBuf,
    pub enabled: bool,
    /// This process's private folder for curl's files; removed at shutdown.
    pub tmp: Option<PathBuf>,
}

/// Not configurable at runtime: only the front ends' real dependencies (the compiled constants) and tests call this.
/// An empty repo and key give the disabled updater: no folder, no thread, no network.
pub fn deps_for(repo: &str, pubkey: &'static str) -> Deps {
    // macOS stays a manual download
    let target = if cfg!(target_os = "macos") { None } else { up::install::self_update_target() };
    deps_with(repo, pubkey, target)
}

fn deps_with(repo: &str, pubkey: &'static str, target: Option<PathBuf>) -> Deps {
    // disabled: no folder, no thread, no network
    let tmp = if up::enabled(repo, pubkey) && target.is_some() { private_tmp() } else { None };
    let exe = target.unwrap_or_default();
    Deps {
        source: Arc::new(GithubSource::new(repo.to_string(), tmp.clone().unwrap_or_default())),
        dl: Arc::new(CurlDownloader::default()),
        verifier: Arc::new(MinisignVerifier { pubkey }),
        installer: Arc::new(FileInstaller::new(exe.clone())),
        exe,
        enabled: tmp.is_some(),
        tmp,
    }
}

/// A new folder under the user's temp folder: `create_dir` fails on an existing (possibly planted) one.
fn private_tmp() -> Option<PathBuf> {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    (0..100u128)
        .map(|n| std::env::temp_dir().join(format!("{}-update-{}-{}", paths::app_name(), std::process::id(), t + n)))
        .find(|d| std::fs::create_dir(d).is_ok())
}

/// One `std::thread` per job.
pub fn spawn_thread(job: Box<dyn FnOnce() + Send>) -> Result<(), String> {
    std::thread::Builder::new().name("updater".into()).spawn(job).map(drop).map_err(|e| e.to_string())
}

/// What may be running when the user asks to install.
#[derive(Clone, Copy, Debug, Default)]
pub struct Activity {
    pub recording: bool,
    pub exporting: bool,
    pub agent_job: bool,
    pub model_download: bool,
    pub transcript: bool,
    pub workflow: bool,
}

/// Why Install must wait, or None. Re-checked in Rust on every click; the disabled button is only a hint.
pub fn busy_reason(a: &Activity) -> Option<&'static str> {
    if a.recording {
        Some("Finish the recording first") // tr
    } else if a.exporting {
        Some("Wait for the export to finish") // tr
    } else if a.agent_job {
        Some("Wait for the agent job to finish") // tr
    } else if a.model_download {
        Some("Wait for the model download to finish") // tr
    } else if a.transcript {
        Some("Wait for the transcript to finish") // tr
    } else if a.workflow {
        Some("Wait for the workflow to finish") // tr
    } else {
        None
    }
}

/// What one repaint of the card shows and asks for.
pub struct Card {
    pub model: CardModel,
    /// `(last_update_check, update_backoff_until)` changed: put them in the settings and save.
    pub save_keys: Option<(i64, i64)>,
    /// The update was just installed: quit, once.
    pub quit: bool,
}

pub struct Updater {
    pub handle: Handle,
    pub deps: Deps,
    /// What `busy_reason` said last, for the install worker (it must not touch the UI).
    pub busy: Arc<Mutex<Option<&'static str>>>,
    pub spawn: Spawn,
    /// The last check was the user's: a dismissed version is shown again only then.
    pub manual: AtomicBool,
    /// Install was clicked and its worker has not reported yet.
    pub pending: AtomicBool,
    /// Install succeeded: `main` relaunches after the normal shutdown.
    pub relaunch: AtomicBool,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn current() -> String {
    flow::ver_string(version::current())
}

impl Updater {
    pub fn new(deps: Deps, spawn: Spawn, keys: &UpdateKeys) -> Arc<Self> {
        let last = (keys.last_update_check > 0).then(|| DateTime::from_timestamp(keys.last_update_check, 0)).flatten();
        let handle = Handle::new(deps.enabled, last);
        handle.set_backoff_until(u64::try_from(keys.update_backoff_until).unwrap_or(0));
        Arc::new(Updater {
            handle,
            deps,
            busy: Default::default(),
            spawn,
            manual: AtomicBool::new(false),
            pending: AtomicBool::new(false),
            relaunch: AtomicBool::new(false),
        })
    }

    /// UI thread: mirrors the busy reason for the workers and says what the card shows.
    pub fn refresh(&self, keys: &UpdateKeys, reason: Option<&'static str>) -> Card {
        *lock(&self.busy) = reason;
        let st = self.handle.state();
        if !matches!(st, UpdateState::Ready { .. }) {
            self.pending.store(false, SeqCst);
        }
        let dismissed = matches!(&st, UpdateState::Available { ver, .. } if *ver == keys.update_dismissed_version && !self.manual.load(SeqCst));
        let v = flow::view(if dismissed { &UpdateState::Idle } else { &st }, &current());
        let model = card_model(&v, reason);
        let last = self.handle.last_check().map_or(0, |t| t.timestamp());
        let backoff = i64::try_from(self.handle.backoff_until()).unwrap_or(i64::MAX);
        let save_keys = ((last, backoff) != (keys.last_update_check, keys.update_backoff_until)).then_some((last, backoff));
        let quit = st == UpdateState::RestartRequired && !self.relaunch.swap(true, SeqCst);
        Card { model, save_keys, quit }
    }

    /// Runs `job` through `spawn`, panic-proof (the flow's worker guard turns a panic into `Error`), then `done`.
    fn launch(&self, job: impl FnOnce(&Handle, &Deps, &Mutex<Option<&'static str>>) + Send + 'static, done: impl FnOnce() + Send + 'static) -> bool {
        let (h, d, b) = (self.handle.clone(), self.deps.clone(), self.busy.clone());
        (self.spawn)(Box::new(move || {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job(&h, &d, &b)));
            done();
        }))
        .is_ok()
    }

    pub fn check(&self, manual: bool, done: impl FnOnce() + Send + 'static) {
        self.manual.store(manual, SeqCst);
        self.launch(move |h, d, _| drop(h.run_check(&*d.source, &SystemClock, version::current(), manual)), done);
    }

    pub fn download(&self, done: impl FnOnce() + Send + 'static) {
        self.launch(|h, d, _| drop(h.run_download(&*d.dl, &*d.verifier, &d.exe, version::current(), &ThreadSleeper)), done);
    }

    /// Only from `Ready`. `reason` is why it must wait, read now.
    pub fn install(&self, reason: Option<&'static str>, done: impl FnOnce() + Send + 'static) {
        if !matches!(self.handle.state(), UpdateState::Ready { .. }) {
            return;
        }
        *lock(&self.busy) = reason;
        self.pending.store(true, SeqCst);
        let started = self.launch(|h, d, busy| drop(h.run_install(&|| *lock(busy), &*d.installer, &d.exe, version::current())), done);
        if !started {
            self.pending.store(false, SeqCst);
        }
    }

    pub fn cancel(&self) {
        self.handle.cancel(&self.deps.exe);
    }

    /// The version the user put off, to be saved as dismissed.
    pub fn later(&self) -> Option<String> {
        let UpdateState::Available { ver, .. } = self.handle.state() else { return None };
        self.manual.store(false, SeqCst);
        Some(ver)
    }

    pub fn auto_due(&self, now: DateTime<Utc>) -> bool {
        self.handle.auto_check_due(now)
    }

    /// `Some(UPDATING)` while an update is installing or the app waits to restart.
    pub fn start_blocked(&self) -> Option<&'static str> {
        let installing = matches!(self.handle.state(), UpdateState::Installing | UpdateState::RestartRequired);
        (self.pending.load(SeqCst) || installing).then_some(UPDATING)
    }

    /// App exit: a running check or download is cancelled (its `.part` deleted) and waited for, at most 2 s; the
    /// private temp folder is removed.
    pub fn shutdown(&self) {
        self.shutdown_with(SHUTDOWN_WAIT);
    }

    fn shutdown_with(&self, limit: Duration) {
        // nothing to replace: there is no download to cancel or `.part` to remove
        if self.deps.exe.as_os_str().is_empty() {
            return;
        }
        if self.handle.state() != UpdateState::RestartRequired {
            self.cancel();
        }
        let end = Instant::now() + limit;
        while self.handle.is_working() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = std::fs::remove_file(up::install::part_path(&self.deps.exe));
        if let Some(t) = &self.deps.tmp {
            let _ = std::fs::remove_dir_all(t);
        }
    }

    /// True once after a successful install; `main` reads it after the normal shutdown.
    pub fn take_relaunch(&self) -> bool {
        self.relaunch.swap(false, SeqCst) && self.handle.state() == UpdateState::RestartRequired
    }

    /// False while a download of this run is working or staged: it is left alone.
    pub fn may_cleanup(&self) -> bool {
        let staged = self.handle.is_working()
            || matches!(self.handle.state(), UpdateState::Downloading { .. } | UpdateState::Ready { .. } | UpdateState::Installing | UpdateState::RestartRequired);
        !staged
    }
}

/// Last step of `main`: with `relaunch` (from `take_relaunch`) starts the updated exe, outside any job of ours; a
/// failure is kept for the next start.
pub fn relaunch_after_exit(relaunch: bool, r: &dyn Relauncher, exe: &Path, record: impl FnOnce(&str)) -> bool {
    if !relaunch {
        return false;
    }
    if r.relaunch(exe).is_err() {
        record(RESTART_FAILED);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn busy_reason_order() {
        let mut a = Activity { recording: true, exporting: true, agent_job: true, model_download: true, transcript: true, workflow: true };
        assert_eq!(busy_reason(&a), Some("Finish the recording first"));
        a.recording = false;
        assert_eq!(busy_reason(&a), Some("Wait for the export to finish"));
        a.exporting = false;
        assert_eq!(busy_reason(&a), Some("Wait for the agent job to finish"));
        a.agent_job = false;
        assert_eq!(busy_reason(&a), Some("Wait for the model download to finish"));
        a.model_download = false;
        assert_eq!(busy_reason(&a), Some("Wait for the transcript to finish"));
        a.transcript = false;
        assert_eq!(busy_reason(&a), Some("Wait for the workflow to finish"));
        a.workflow = false;
        assert_eq!(busy_reason(&a), None);
    }

    #[test]
    fn each_process_gets_its_own_temp_folder() {
        let target = || Some(PathBuf::from("app"));
        let (a, b) = (deps_with("o/r", "RWx", target()), deps_with("o/r", "RWx", target()));
        let (ta, tb) = (a.tmp.clone().unwrap(), b.tmp.clone().unwrap());
        assert!(a.enabled && ta != tb && ta.is_dir() && tb.is_dir());
        let pid = std::process::id().to_string();
        assert!(ta.starts_with(std::env::temp_dir()) && ta.file_name().unwrap().to_string_lossy().contains(&pid));
        let _ = (std::fs::remove_dir(ta), std::fs::remove_dir(tb));
    }

    #[test]
    fn nothing_to_replace_means_disabled() {
        let d = deps_with("o/r", "RWx", None);
        assert!(!d.enabled && d.tmp.is_none() && d.exe.as_os_str().is_empty());
    }

    #[test]
    fn install_is_refused_with_a_reason() {
        fn inline(job: Box<dyn FnOnce() + Send>) -> Result<(), String> {
            job();
            Ok(())
        }
        let updater = Updater::new(deps_for("", ""), inline, &UpdateKeys::default());
        // disabled and not Ready: a click does nothing and blocks no recording
        updater.install(Some("Finish the recording first"), || panic!("no worker"));
        assert_eq!(updater.start_blocked(), None);
        let card = updater.refresh(&UpdateKeys::default(), Some("Finish the recording first"));
        assert!(card.model.disabled && !card.quit);
        assert_eq!(*lock(&updater.busy), Some("Finish the recording first"));
    }
}
