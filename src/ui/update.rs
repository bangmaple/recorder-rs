//! Updater glue: the General page card, the busy gate and the hand-off of the relaunch to `main`.
//! The card always shows `Handle::state()` as read on the UI thread; workers never post a result, so a late worker can
//! not paint over a newer state, and `Handle` runs one worker at a time.

use crate::App;
use chrono::{DateTime, Utc};
use recorder::update::card::{card_model, notes_url_openable};
use recorder::update::flow::{self, Handle, SystemClock, ThreadSleeper, UpdateState};
use recorder::update::{self as up, version, CurlDownloader, Downloader, FileInstaller, GithubSource, Installer, MinisignVerifier, ReleaseSource, Relauncher, Verifier};
use slint::{ComponentHandle, Timer, TimerMode};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Every start path (REC, F12, meeting, agent start, export, agent jobs) refuses with this while an update installs.
pub const UPDATING: &str = "An update is being installed; the app restarts in a moment";
/// Left for the next start when the updated app could not be started.
pub const RESTART_FAILED: &str = "Updated; restart failed, start the app manually";
/// `.old` from the last update is kept until this run has been up for a while.
const CLEANUP_DELAY: Duration = Duration::from_secs(10);
const SHUTDOWN_WAIT: Duration = Duration::from_secs(2);
const TICK: Duration = Duration::from_millis(250);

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
    /// Writes settings.json (the update keys ride along).
    pub persist: fn(&App) -> Result<bool, String>,
    /// Opens a release-notes URL that passed `notes_url_openable`.
    pub open: fn(&App, String),
}

pub fn real_deps() -> Deps {
    // an OS whose updates come from the package manager gets the disabled card (no folder, thread or network);
    // its reason is shown by the card through `ui_caps`
    if matches!(recorder::platform::caps::support(recorder::platform::caps::Capability::SelfUpdate), recorder::platform::caps::Support::No(_)) {
        return deps_for("", "");
    }
    deps_for(up::UPDATE_REPO, up::UPDATE_PUBKEY)
}

/// Not configurable at runtime: only `real_deps` (the compiled constants) and tests call this.
fn deps_for(repo: &str, pubkey: &'static str) -> Deps {
    let exe = std::env::current_exe().unwrap_or_default();
    // disabled: no folder, no thread, no network
    let tmp = if up::enabled(repo, pubkey) { private_tmp() } else { None };
    Deps {
        source: Arc::new(GithubSource::new(repo.to_string(), tmp.clone().unwrap_or_default())),
        dl: Arc::new(CurlDownloader::default()),
        verifier: Arc::new(MinisignVerifier { pubkey }),
        installer: Arc::new(FileInstaller { exe: exe.clone() }),
        exe,
        enabled: tmp.is_some(),
        tmp,
        persist: super::settings::persist_settings,
        open: open_notes,
    }
}

/// A new folder under the user's temp folder: `create_dir` fails on an existing (possibly planted) one.
fn private_tmp() -> Option<PathBuf> {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    (0..100u128)
        .map(|n| std::env::temp_dir().join(format!("recorder-rs-update-{}-{}", std::process::id(), t + n)))
        .find(|d| std::fs::create_dir(d).is_ok())
}

fn open_notes(ui: &App, url: String) {
    super::videos::shell_off_ui(ui, move || {
        super::videos::shell_open_worker(Path::new(&url)).map_err(|c| format!("Could not open the release notes (ShellExecute code {c})"))
    });
}

/// One `std::thread` per job.
pub fn spawn_thread(job: Box<dyn FnOnce() + Send>) -> Result<(), String> {
    std::thread::Builder::new().name("updater".into()).spawn(job).map(drop).map_err(|e| e.to_string())
}

struct Wired {
    handle: Handle,
    deps: Deps,
    /// What `busy_for_update` said last, for the install worker (it must not touch the UI).
    busy: Arc<Mutex<Option<&'static str>>>,
    spawn: Spawn,
    /// The last check was the user's: a dismissed version is shown again only then.
    manual: Cell<bool>,
}

thread_local! {
    static WIRED: RefCell<Option<Rc<Wired>>> = const { RefCell::new(None) };
    /// Install was clicked and its worker has not reported yet (UI thread).
    static PENDING: Cell<bool> = const { Cell::new(false) };
    /// Install succeeded: `main` relaunches after the normal shutdown.
    static RELAUNCH: Cell<bool> = const { Cell::new(false) };
}

fn wired() -> Option<Rc<Wired>> {
    WIRED.with(|w| w.borrow().clone())
}

fn state() -> Option<UpdateState> {
    wired().map(|w| w.handle.state())
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// UI thread: `Some(UPDATING)` while an update is installing or the app waits to restart.
pub fn start_blocked() -> Option<&'static str> {
    let installing = matches!(state(), Some(UpdateState::Installing | UpdateState::RestartRequired));
    (PENDING.with(Cell::get) || installing).then_some(UPDATING)
}

/// Why Install must wait, or None. Re-checked in Rust on every click; the disabled button is only a hint.
pub fn busy_for_update(ui: &App) -> Option<&'static str> {
    if ui.get_recording() || ui.get_busy() {
        Some("Finish the recording first")
    } else if ui.get_exporting() {
        Some("Wait for the export to finish")
    } else if super::mcp::agent_job_running() {
        Some("Wait for the agent job to finish")
    } else if ui.get_sub_downloading() {
        Some("Wait for the model download to finish")
    } else if super::transcript::running() || super::transcript::queued() {
        Some("Wait for the transcript to finish")
    } else {
        None
    }
}

fn current() -> String {
    flow::ver_string(version::current())
}

/// UI thread: mirrors the busy reason for the workers, paints the card, saves changed update keys and quits the
/// event loop once the update is installed.
fn refresh(ui: &App) {
    let Some(w) = wired() else { return };
    let reason = busy_for_update(ui);
    *lock(&w.busy) = reason;
    let st = w.handle.state();
    if !matches!(st, UpdateState::Ready { .. }) {
        PENDING.with(|p| p.set(false));
    }
    let keys = super::settings::update_keys();
    let dismissed = matches!(&st, UpdateState::Available { ver, .. } if *ver == keys.update_dismissed_version && !w.manual.get());
    let v = flow::view(if dismissed { &UpdateState::Idle } else { &st }, &current());
    let c = card_model(&v, reason);
    ui.set_update_disabled(c.disabled);
    ui.set_update_text(c.text.into());
    ui.set_update_notes(c.notes.into());
    ui.set_update_notes_url(c.notes_url.into());
    ui.set_update_action(c.action);
    ui.set_update_progress(c.progress);
    ui.set_update_busy(!c.button_enabled);
    if !c.tooltip.is_empty() {
        ui.set_update_busy_reason(c.tooltip.into());
    }
    let last = w.handle.last_check().map_or(0, |t| t.timestamp());
    let backoff = i64::try_from(w.handle.backoff_until()).unwrap_or(i64::MAX);
    if (last, backoff) != (keys.last_update_check, keys.update_backoff_until) {
        super::settings::set_update_keys(|k| {
            k.last_update_check = last;
            k.update_backoff_until = backoff;
        });
        let _ = (w.deps.persist)(ui);
    }
    if st == UpdateState::RestartRequired && !RELAUNCH.with(|r| r.replace(true)) {
        let _ = slint::quit_event_loop();
    }
}

/// Runs `job` through `spawn`, panic-proof (the flow's worker guard turns a panic into `Error`), then repaints.
fn launch(ui: &App, w: &Wired, job: impl FnOnce(&Handle, &Deps, &Mutex<Option<&'static str>>) + Send + 'static) -> bool {
    let (h, d, b, weak) = (w.handle.clone(), w.deps.clone(), w.busy.clone(), ui.as_weak());
    let ok = (w.spawn)(Box::new(move || {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job(&h, &d, &b)));
        let _ = weak.upgrade_in_event_loop(|ui| refresh(&ui));
    }))
    .is_ok();
    refresh(ui);
    ok
}

fn check(ui: &App, w: &Wired, manual: bool) {
    w.manual.set(manual);
    launch(ui, w, move |h, d, _| drop(h.run_check(&*d.source, &SystemClock, version::current(), manual)));
}

/// Wires the card. Disabled: the fixed text only, no callbacks, no thread, no network. Otherwise the auto-check
/// runs when it is due (never downloads); the returned timer repaints the card and must live as long as the UI.
pub fn wire(ui: &App, deps: Deps, spawn: Spawn, now: DateTime<Utc>) -> Option<Timer> {
    let keys = super::settings::update_keys();
    let last = (keys.last_update_check > 0).then(|| DateTime::from_timestamp(keys.last_update_check, 0)).flatten();
    let handle = Handle::new(deps.enabled, last);
    handle.set_backoff_until(u64::try_from(keys.update_backoff_until).unwrap_or(0));
    let enabled = deps.enabled;
    let w = Rc::new(Wired { handle, deps, busy: Default::default(), spawn, manual: Cell::new(false) });
    WIRED.with(|x| *x.borrow_mut() = Some(w.clone()));
    PENDING.with(|p| p.set(false));
    RELAUNCH.with(|r| r.set(false));
    refresh(ui);
    if !enabled {
        return None;
    }
    let weak = ui.as_weak();
    let on = move |f: fn(&App, &Wired)| {
        let weak = weak.clone();
        move || {
            if let (Some(ui), Some(w)) = (weak.upgrade(), wired()) {
                f(&ui, &w);
            }
        }
    };
    ui.on_update_check(on(|ui, w| check(ui, w, true)));
    ui.on_update_download(on(|ui, w| {
        launch(ui, w, |h, d, _| drop(h.run_download(&*d.dl, &*d.verifier, &d.exe, version::current(), &ThreadSleeper)));
    }));
    ui.on_update_install(on(|ui, w| {
        if !matches!(w.handle.state(), UpdateState::Ready { .. }) {
            return;
        }
        *lock(&w.busy) = busy_for_update(ui);
        PENDING.with(|p| p.set(true));
        let started = launch(ui, w, |h, d, busy| drop(h.run_install(&|| *lock(busy), &*d.installer, &d.exe, version::current())));
        if !started {
            PENDING.with(|p| p.set(false));
        }
    }));
    ui.on_update_cancel(on(|ui, w| {
        w.handle.cancel(&w.deps.exe);
        refresh(ui);
    }));
    ui.on_update_later(on(|ui, w| {
        if let UpdateState::Available { ver, .. } = w.handle.state() {
            super::settings::set_update_keys(|k| k.update_dismissed_version = ver);
            w.manual.set(false);
            let _ = (w.deps.persist)(ui);
            refresh(ui);
        }
    }));
    ui.on_open_notes(on(|ui, w| {
        let url = ui.get_update_notes_url().to_string();
        if notes_url_openable(&url) {
            (w.deps.open)(ui, url);
        }
    }));
    if ui.get_auto_check_updates() && w.handle.auto_check_due(now) && busy_for_update(ui).is_none() {
        check(ui, &w, false);
    }
    let timer = Timer::default();
    let weak = ui.as_weak();
    timer.start(TimerMode::Repeated, TICK, move || {
        if let Some(ui) = weak.upgrade() {
            refresh(&ui);
        }
    });
    Some(timer)
}

/// `.old`, `.new` and `.part` from earlier runs go only after `CLEANUP_DELAY`, so a broken new version that dies at
/// start still leaves `.old` to rename back; a download of this run is left alone.
pub fn schedule_cleanup(exe: PathBuf, after: impl FnOnce(Duration, Box<dyn FnOnce()>)) {
    after(
        CLEANUP_DELAY,
        Box::new(move || {
            let staged = wired().is_some_and(|w| {
                w.handle.is_working() || matches!(w.handle.state(), UpdateState::Downloading { .. } | UpdateState::Ready { .. } | UpdateState::Installing | UpdateState::RestartRequired)
            });
            if !staged {
                up::cleanup_stale(&exe);
            }
        }),
    );
}

/// App exit: a running check or download is cancelled (its `.part` deleted) and waited for, at most 2 s; the
/// private temp folder is removed.
pub fn shutdown() {
    shutdown_with(SHUTDOWN_WAIT);
}

fn shutdown_with(limit: Duration) {
    let Some(w) = wired() else { return };
    if w.handle.state() != UpdateState::RestartRequired {
        w.handle.cancel(&w.deps.exe);
    }
    let end = Instant::now() + limit;
    while w.handle.is_working() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = std::fs::remove_file(up::install::part_path(&w.deps.exe));
    if let Some(t) = &w.deps.tmp {
        let _ = std::fs::remove_dir_all(t);
    }
}

/// True once after a successful install (UI thread); `main` reads it after the normal shutdown.
pub fn take_relaunch() -> bool {
    RELAUNCH.with(|r| r.replace(false)) && state() == Some(UpdateState::RestartRequired)
}

/// Last step of `main`: starts the updated exe, outside any job of ours; a failure is kept for the next start.
pub fn relaunch_after_exit(r: &dyn Relauncher, exe: &Path, record: impl FnOnce(&str)) -> bool {
    if !take_relaunch() {
        return false;
    }
    if r.relaunch(exe).is_err() {
        record(RESTART_FAILED);
    }
    true
}

#[cfg(test)]
pub fn set_pending_for_test(on: bool) {
    PENDING.with(|p| p.set(on));
}

#[cfg(test)]
mod tests;
