use super::install::{new_path, part_path, Installer};
use super::verify::{expected_hex, hex_eq, host_allowed, sha256_file, Verifier, DOWNLOAD_HOSTS};
use super::version::{due, is_newer, parse_version};
use super::{offer, pick_assets, Downloader, Release, ReleaseSource, UpdateError, Ver, EXE_ASSET, MAX_SIG};
use chrono::{DateTime, Utc};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

const SUMS_ASSET: &str = "SHA256SUMS";
const MIN_BACKOFF: u64 = 3600;
const MAX_BACKOFF: u64 = 24 * 3600;
const RENAME_TRIES: u32 = 3;
const RENAME_WAIT: Duration = Duration::from_millis(200);

pub trait Clock: Send + Sync {
    fn now(&self) -> DateTime<Utc>;
}
pub struct SystemClock;
impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

pub trait Sleeper: Send + Sync {
    fn sleep(&self, d: Duration);
}
pub struct ThreadSleeper;
impl Sleeper for ThreadSleeper {
    fn sleep(&self, d: Duration) {
        std::thread::sleep(d)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ErrKind {
    Network,
    RateLimited { until: u64 },
    Busy(&'static str),
    Verify,
    Install,
    Other,
}

#[derive(Debug, Clone, PartialEq)]
pub enum UpdateState {
    Disabled,
    Idle,
    Checking,
    UpToDate,
    NoRelease,
    Available { ver: String, notes: String, size: u64, url: String },
    Downloading { ver: String, progress: u8 },
    Ready { ver: String, sha: String },
    Installing,
    RestartRequired,
    Error { message: String, kind: ErrKind },
    Cancelled,
}

#[derive(Debug, Clone)]
pub enum Event {
    Check { manual: bool },
    Checked { manual: bool, result: Result<Option<Release>, UpdateError> },
    Download,
    Progress(u8),
    Downloaded(Result<(String, String), UpdateError>),
    Install,
    Installed(Result<(), UpdateError>),
    /// The busy gate said no; carries its reason.
    Refused(&'static str),
    Cancel,
}

/// User copy. `Install(_)` text holds a directory path, so it is never echoed here.
pub fn error_text(e: &UpdateError) -> String {
    match e {
        UpdateError::Disabled => crate::i18n::tr("Updates: no update source configured").into_owned(),
        UpdateError::Network(m) => crate::i18n::trf("Update check failed: {0}", &[m]),
        UpdateError::RateLimited { .. } => crate::i18n::tr("GitHub rate limit reached; try again later").into_owned(),
        UpdateError::NoRelease => crate::i18n::tr("No releases published yet").into_owned(),
        UpdateError::Malformed(_) | UpdateError::NoAsset if cfg!(target_os = "linux") => crate::i18n::tr("Release has no Linux build").into_owned(),
        UpdateError::Malformed(_) | UpdateError::NoAsset => crate::i18n::tr("Release has no Windows build").into_owned(),
        UpdateError::TooLarge => crate::i18n::tr("Update is too large").into_owned(),
        UpdateError::BadHost(_) | UpdateError::BadSize | UpdateError::BadDigest | UpdateError::BadSignature => {
            crate::i18n::tr("Update failed verification and was deleted").into_owned()
        }
        UpdateError::Busy => crate::i18n::tr("Finish recording, export and agent jobs first").into_owned(),
        UpdateError::NoWriteAccess(_) => crate::i18n::tr("Install failed: no write access to the app folder; download manually").into_owned(),
        UpdateError::RestoreFailed { backup, target, .. } => {
            let name = |p: &Path| p.file_name().unwrap_or_default().to_string_lossy().into_owned();
            crate::i18n::trf("Install failed; rename {0} back to {1}", &[&name(backup), &name(target)])
        }
        UpdateError::Install(_) => crate::i18n::tr("Install failed").into_owned(),
        UpdateError::Cancelled => crate::i18n::tr("Update cancelled").into_owned(),
        UpdateError::NotNewer => crate::i18n::tr("This version is already installed or newer").into_owned(),
    }
}

fn kind_of(e: &UpdateError) -> ErrKind {
    match e {
        UpdateError::Network(_) => ErrKind::Network,
        UpdateError::RateLimited { reset_epoch } => ErrKind::RateLimited { until: *reset_epoch },
        UpdateError::BadHost(_) | UpdateError::BadSize | UpdateError::BadDigest | UpdateError::BadSignature => ErrKind::Verify,
        UpdateError::Install(_) | UpdateError::NoWriteAccess(_) | UpdateError::RestoreFailed { .. } => ErrKind::Install,
        _ => ErrKind::Other,
    }
}

fn error(e: &UpdateError) -> UpdateState {
    UpdateState::Error { message: error_text(e), kind: kind_of(e) }
}

pub fn ver_string(v: Ver) -> String {
    format!("{}.{}.{}", v.0, v.1, v.2)
}

fn available(r: &Release) -> UpdateState {
    UpdateState::Available {
        ver: ver_string(r.version),
        notes: r.notes.clone(),
        size: pick_assets(r).map_or(0, |(e, _)| e.size),
        url: r.html_url.clone(),
    }
}

/// Pure transition; `None` = illegal for this state.
pub fn transition(s: &UpdateState, e: Event) -> Option<UpdateState> {
    use UpdateState as S;
    Some(match (s, e) {
        (S::Idle | S::UpToDate | S::NoRelease | S::Available { .. } | S::Error { .. } | S::Cancelled, Event::Check { .. }) => S::Checking,
        (S::Checking, Event::Checked { manual, result }) => match result {
            Ok(Some(r)) => available(&r),
            Ok(None) => S::UpToDate,
            Err(UpdateError::NoRelease) => S::NoRelease,
            Err(UpdateError::Disabled) => S::Disabled,
            Err(UpdateError::Cancelled) => S::Cancelled,
            Err(UpdateError::Network(_) | UpdateError::RateLimited { .. }) if !manual => S::Idle,
            Err(e) => error(&e),
        },
        (S::Available { ver, .. }, Event::Download) => S::Downloading { ver: ver.clone(), progress: 0 },
        (S::Downloading { ver, progress }, Event::Progress(p)) => {
            S::Downloading { ver: ver.clone(), progress: (*progress).max(p.min(100)) }
        }
        (S::Downloading { .. }, Event::Downloaded(r)) => match r {
            Ok((ver, sha)) => S::Ready { ver, sha },
            Err(UpdateError::Cancelled) => S::Cancelled,
            Err(e) => error(&e),
        },
        (S::Ready { .. }, Event::Install) => S::Installing,
        (S::Installing, Event::Installed(r)) => match r {
            Ok(()) => S::RestartRequired,
            Err(UpdateError::Cancelled) => S::Cancelled,
            Err(e) => error(&e),
        },
        (S::Installing, Event::Refused(reason)) => {
            S::Error { message: error_text(&UpdateError::Busy), kind: ErrKind::Busy(reason) }
        }
        (S::Checking | S::Available { .. } | S::Downloading { .. } | S::Ready { .. }, Event::Cancel) => S::Cancelled,
        _ => return None,
    })
}

/// Illegal events leave the state unchanged.
pub fn step(s: &UpdateState, e: Event) -> UpdateState {
    transition(s, e).unwrap_or_else(|| s.clone())
}

/// `latest` -> `offer` -> assets present. `Ok(None)` = nothing newer.
pub fn check(src: &dyn ReleaseSource, current: Ver) -> Result<Option<Release>, UpdateError> {
    match offer(src.latest()?, current) {
        Some(r) => {
            pick_assets(&r)?;
            Ok(Some(r))
        }
        None => Ok(None),
    }
}

fn cancelled(c: &AtomicBool) -> Result<(), UpdateError> {
    if c.load(Ordering::SeqCst) {
        Err(UpdateError::Cancelled)
    } else {
        Ok(())
    }
}

fn discard(exe: &Path) {
    let _ = std::fs::remove_file(part_path(exe));
    let _ = std::fs::remove_file(new_path(exe));
}

/// Says "no write access" before the download, not as a curl write error in the middle of it.
#[cfg(unix)]
fn writable(exe: &Path) -> Result<(), UpdateError> {
    use std::io::ErrorKind::{PermissionDenied, ReadOnlyFilesystem};
    let part = part_path(exe);
    match std::fs::File::create_new(&part) {
        Err(e) if matches!(e.kind(), PermissionDenied | ReadOnlyFilesystem) => {
            Err(UpdateError::NoWriteAccess(exe.parent().unwrap_or(Path::new(".")).display().to_string()))
        }
        r => {
            if r.is_ok() {
                let _ = std::fs::remove_file(part);
            }
            Ok(())
        }
    }
}

fn io_err(_: std::io::Error) -> UpdateError {
    UpdateError::Install("cannot read the download".into())
}

fn fetch_checked(dl: &dyn Downloader, url: &str, max: u64, exe: &Path, cancel: &AtomicBool, progress: &(dyn Fn(u64) + Sync)) -> Result<(), UpdateError> {
    let fin = dl.fetch(url, max, &new_path(exe), cancel, progress)?;
    if !host_allowed(&fin, DOWNLOAD_HOSTS) {
        return Err(UpdateError::BadHost("download redirect".into()));
    }
    cancelled(cancel)
}

fn fetch_text(dl: &dyn Downloader, url: &str, exe: &Path, cancel: &AtomicBool) -> Result<String, UpdateError> {
    fetch_checked(dl, url, MAX_SIG, exe, cancel, &|_| {})?;
    let part = part_path(exe);
    let md = std::fs::symlink_metadata(&part).map_err(io_err)?;
    if !md.is_file() || md.len() > MAX_SIG {
        return Err(UpdateError::TooLarge);
    }
    let bytes = std::fs::read(&part).map_err(io_err)?;
    let _ = std::fs::remove_file(&part);
    String::from_utf8(bytes).map_err(|_| UpdateError::Malformed("text asset".into()))
}

fn sums_entry(text: &str) -> Result<String, UpdateError> {
    let mut found = text.lines().filter_map(|l| {
        let (h, n) = l.trim().split_once(char::is_whitespace)?;
        (n.trim().trim_start_matches('*') == EXE_ASSET).then(|| h.to_string())
    });
    match (found.next(), found.next()) {
        (Some(h), None) if h.len() == 64 && h.bytes().all(|c| c.is_ascii_hexdigit()) => Ok(h),
        (Some(_), None) => Err(UpdateError::Malformed("SHA256SUMS".into())),
        (Some(_), Some(_)) => Err(UpdateError::Malformed("SHA256SUMS".into())),
        (None, _) => Err(UpdateError::BadDigest),
    }
}

fn rename_retry(from: &Path, to: &Path, sleeper: &dyn Sleeper) -> Result<(), UpdateError> {
    let mut n = 0;
    loop {
        match std::fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e) if n < RENAME_TRIES && matches!(e.raw_os_error(), Some(5 | 32 | 33)) => {
                n += 1;
                sleeper.sleep(RENAME_WAIT);
            }
            Err(_) => return Err(UpdateError::Install("cannot finish the download".into())),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn download_inner(
    r: &Release,
    dl: &dyn Downloader,
    v: &dyn Verifier,
    exe: &Path,
    current: Ver,
    cancel: &AtomicBool,
    sleeper: &dyn Sleeper,
    progress: &(dyn Fn(u8) + Sync),
) -> Result<(String, String), UpdateError> {
    let (exe_a, sig_a) = pick_assets(r)?;
    if parse_version(&r.tag) != Some(r.version) {
        return Err(UpdateError::Malformed("tag".into()));
    }
    if !is_newer(r.version, current) {
        return Err(UpdateError::NotNewer);
    }
    // The signed comment must name exactly the version that passed `is_newer`.
    let ver = ver_string(r.version);
    discard(exe);
    #[cfg(unix)]
    writable(exe)?;
    cancelled(cancel)?;
    let sig = fetch_text(dl, &sig_a.url, exe, cancel)?;
    let want = match &exe_a.digest {
        Some(d) => expected_hex(d)?.to_string(),
        None => {
            let sums = r.assets.iter().find(|a| a.name == SUMS_ASSET).ok_or(UpdateError::NoAsset)?;
            sums_entry(&fetch_text(dl, &sums.url, exe, cancel)?)?
        }
    };
    let size = exe_a.size;
    fetch_checked(dl, &exe_a.url, size, exe, cancel, &|n| progress((n.saturating_mul(100) / size.max(1)).min(100) as u8))?;
    let part = part_path(exe);
    let md = std::fs::symlink_metadata(&part).map_err(io_err)?;
    if !md.is_file() || md.len() != size {
        return Err(UpdateError::BadSize);
    }
    let sha = sha256_file(&part)?;
    if !hex_eq(&sha, &want) {
        return Err(UpdateError::BadDigest);
    }
    v.verify_read(&mut std::fs::File::open(&part).map_err(io_err)?, &sig, &ver)?;
    if !hex_eq(&sha256_file(&part)?, &sha) {
        return Err(UpdateError::BadDigest);
    }
    cancelled(cancel)?;
    rename_retry(&part, &new_path(exe), sleeper)?;
    Ok((ver, sha))
}

/// Downloads to `<exe>.new.part`, verifies that exact file (size, SHA-256, signature bound to the version), then
/// renames it to `<exe>.new`. Returns `(version, sha256)`. Any error removes `.part` and `.new`.
#[allow(clippy::too_many_arguments)]
pub fn download(
    r: &Release,
    dl: &dyn Downloader,
    v: &dyn Verifier,
    exe: &Path,
    current: Ver,
    cancel: &AtomicBool,
    sleeper: &dyn Sleeper,
    progress: &(dyn Fn(u8) + Sync),
) -> Result<(String, String), UpdateError> {
    let res = download_inner(r, dl, v, exe, current, cancel, sleeper, progress);
    if res.is_err() {
        discard(exe);
    }
    res
}

/// Refuses while `busy` names a reason, on cancel, when `ver` is no longer newer than `current`, or when
/// `<exe>.new` no longer hashes to `sha`. Removes `.new` on any error except a failed install that left no exe.
pub fn install(
    busy: &dyn Fn() -> Option<&'static str>,
    cancel: &AtomicBool,
    current: Ver,
    ver: &str,
    sha: &str,
    inst: &dyn Installer,
    exe: &Path,
) -> Result<(), UpdateError> {
    let res = (|| {
        if busy().is_some() {
            return Err(UpdateError::Busy);
        }
        cancelled(cancel)?;
        let v = parse_version(&format!("v{ver}")).ok_or_else(|| UpdateError::Malformed("version".into()))?;
        if !is_newer(v, current) {
            return Err(UpdateError::NotNewer);
        }
        let new = new_path(exe);
        if !hex_eq(&sha256_file(&new)?, sha) {
            return Err(UpdateError::BadDigest);
        }
        inst.install(&new)
    })();
    if let Err(e) = &res {
        if !(matches!(e, UpdateError::Install(_) | UpdateError::RestoreFailed { .. }) && std::fs::symlink_metadata(exe).is_err()) {
            discard(exe);
        }
    }
    res
}

/// 0 or a past reset => 1 h; never more than 24 h away.
pub fn clamp_reset(reset: u64, now: u64) -> u64 {
    if reset <= now {
        now + MIN_BACKOFF
    } else {
        reset.min(now + MAX_BACKOFF)
    }
}

fn normalize(e: UpdateError, now: u64) -> UpdateError {
    match e {
        UpdateError::RateLimited { reset_epoch } => UpdateError::RateLimited { reset_epoch: clamp_reset(reset_epoch, now) },
        UpdateError::Network(m) if m == "HTTP 403" || m == "HTTP 429" => UpdateError::RateLimited { reset_epoch: clamp_reset(0, now) },
        e => e,
    }
}

struct Inner {
    state: UpdateState,
    cancel: Arc<AtomicBool>,
    working: bool,
    backoff_until: u64,
    last_check: Option<DateTime<Utc>>,
    release: Option<Release>,
    detail: String,
}

/// Shared, cloneable observer and driver of one updater. The UI polls `state`/`view`; workers call `run_*`.
#[derive(Clone)]
pub struct Handle(Arc<Mutex<Inner>>);

impl Handle {
    pub fn new(enabled: bool, last_check: Option<DateTime<Utc>>) -> Self {
        Self(Arc::new(Mutex::new(Inner {
            state: if enabled { UpdateState::Idle } else { UpdateState::Disabled },
            cancel: Arc::new(AtomicBool::new(false)),
            working: false,
            backoff_until: 0,
            last_check,
            release: None,
            detail: String::new(),
        })))
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn state(&self) -> UpdateState {
        self.lock().state.clone()
    }

    pub fn view(&self, current: &str) -> UpdateView {
        view(&self.lock().state, current)
    }

    /// Raw failure text for a log file. Can hold paths: never show it, never send it to MCP.
    pub fn detail(&self) -> String {
        self.lock().detail.clone()
    }

    pub fn last_check(&self) -> Option<DateTime<Utc>> {
        self.lock().last_check
    }

    pub fn backoff_until(&self) -> u64 {
        self.lock().backoff_until
    }

    /// Restores a rate-limit backoff saved by an earlier run.
    pub fn set_backoff_until(&self, until: u64) {
        self.lock().backoff_until = until;
    }

    /// A worker holds the slot (a cancelled one too, until it returns).
    pub fn is_working(&self) -> bool {
        self.lock().working
    }

    /// Auto-check gate: enabled, idle, 24 h since the last check and not backing off.
    pub fn auto_check_due(&self, now: DateTime<Utc>) -> bool {
        let g = self.lock();
        !g.working && g.state == UpdateState::Idle && now.timestamp() as u64 >= g.backoff_until && due(g.last_check, now)
    }

    fn apply(&self, e: Event) -> bool {
        let mut g = self.lock();
        match transition(&g.state, e) {
            Some(s) => {
                g.state = s;
                true
            }
            None => false,
        }
    }

    /// Cancels the running stage; with no worker running, also deletes a verified `.new`.
    pub fn cancel(&self, exe: &Path) {
        let mut g = self.lock();
        g.cancel.store(true, Ordering::SeqCst);
        if let Some(s) = transition(&g.state, Event::Cancel) {
            g.state = s;
        }
        if !g.working {
            drop(g);
            discard(exe);
        }
    }

    /// One worker at a time: a second start is `Busy`; an event illegal for the state is `Busy`, or `Disabled`.
    fn begin(&self, e: Event, exe: Option<&Path>) -> Result<Worker, UpdateError> {
        let mut g = self.lock();
        if g.state == UpdateState::Disabled {
            return Err(UpdateError::Disabled);
        }
        let next = if g.working { None } else { transition(&g.state, e) };
        let Some(next) = next else { return Err(UpdateError::Busy) };
        let prev = std::mem::replace(&mut g.state, next);
        g.working = true;
        g.cancel.store(false, Ordering::SeqCst);
        Ok(Worker { h: self.clone(), cancel: g.cancel.clone(), prev, exe: exe.map(Path::to_path_buf), done: false })
    }

    fn finish(&self, mut w: Worker, e: Event, detail: String) {
        w.done = true;
        let mut g = self.lock();
        if let Some(s) = transition(&g.state, e) {
            g.state = s;
        }
        g.working = false;
        g.detail = detail;
    }

    /// Blocking: call on a worker thread. `Err` = refused to start (nothing ran); the outcome is in the state.
    pub fn run_check(&self, src: &dyn ReleaseSource, clock: &dyn Clock, current: Ver, manual: bool) -> Result<(), UpdateError> {
        let w = self.begin(Event::Check { manual }, None)?;
        let cancel = w.cancel.clone();
        let now = clock.now();
        let epoch = now.timestamp().max(0) as u64;
        let backoff = self.backoff_until();
        let result = if backoff > epoch {
            Err(UpdateError::RateLimited { reset_epoch: backoff })
        } else if let Err(e) = cancelled(&cancel) {
            Err(e)
        } else {
            self.lock().last_check = Some(now);
            let r = check(src, current);
            cancelled(&cancel).and(r)
        };
        let result = result.map_err(|e| normalize(e, epoch));
        let mut detail = String::new();
        if let Err(e) = &result {
            detail = format!("{e:?}");
            if let UpdateError::RateLimited { reset_epoch } = e {
                let mut g = self.lock();
                g.backoff_until = g.backoff_until.max(*reset_epoch);
            }
        }
        if let Ok(Some(r)) = &result {
            self.lock().release = Some(r.clone());
        }
        self.finish(w, Event::Checked { manual, result }, detail);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn run_download(&self, dl: &dyn Downloader, v: &dyn Verifier, exe: &Path, current: Ver, sleeper: &dyn Sleeper) -> Result<(), UpdateError> {
        let w = self.begin(Event::Download, Some(exe))?;
        let cancel = w.cancel.clone();
        let release = self.lock().release.clone();
        let result = match &release {
            Some(r) => download(r, dl, v, exe, current, &cancel, sleeper, &|p| {
                self.apply(Event::Progress(p));
            }),
            None => Err(UpdateError::NoRelease),
        };
        let detail = result.as_ref().err().map(|e| format!("{e:?}")).unwrap_or_default();
        self.finish(w, Event::Downloaded(result), detail);
        if !matches!(self.state(), UpdateState::Ready { .. }) {
            discard(exe);
        }
        Ok(())
    }

    pub fn run_install(&self, busy: &dyn Fn() -> Option<&'static str>, inst: &dyn Installer, exe: &Path, current: Ver) -> Result<(), UpdateError> {
        let w = self.begin(Event::Install, None)?;
        let cancel = w.cancel.clone();
        let UpdateState::Ready { ver, sha } = w.prev.clone() else { return Err(UpdateError::Busy) };
        let reason = std::cell::Cell::new(None);
        let result = install(
            &|| {
                reason.set(busy());
                reason.get()
            },
            &cancel,
            current,
            &ver,
            &sha,
            inst,
            exe,
        );
        let detail = result.as_ref().err().map(|e| format!("{e:?}")).unwrap_or_default();
        match (&result, reason.get()) {
            (Err(UpdateError::Busy), Some(r)) => self.finish(w, Event::Refused(r), detail),
            _ => self.finish(w, Event::Installed(result), detail),
        }
        Ok(())
    }
}

/// Held by the thread doing the work. If it is dropped without `finish` (a panic in a source, downloader,
/// verifier or installer), the state becomes `Error`, the slot is freed and a started download is discarded.
struct Worker {
    h: Handle,
    cancel: Arc<AtomicBool>,
    prev: UpdateState,
    exe: Option<PathBuf>,
    done: bool,
}

impl Drop for Worker {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        {
            let mut g = self.h.lock();
            g.state = UpdateState::Error { message: crate::i18n::tr("Update failed unexpectedly").into_owned(), kind: ErrKind::Other };
            g.working = false;
            g.detail = "worker panicked".into();
        }
        if let Some(exe) = &self.exe {
            discard(exe);
        }
    }
}

pub struct UpdateView {
    pub text: String,
    /// 0 none, 1 check, 2 download, 3 install
    pub action: i32,
    /// -1 hidden
    pub progress: f32,
    pub notes_url: String,
    /// Release notes as published (already sanitised by the flow); the card elides them, plain text only
    pub notes: String,
    pub disabled: bool,
}

pub fn view(s: &UpdateState, current: &str) -> UpdateView {
    let v = |text: String, action: i32| UpdateView { text, action, progress: -1.0, notes_url: String::new(), notes: String::new(), disabled: false };
    match s {
        UpdateState::Disabled => UpdateView { disabled: true, ..v(error_text(&UpdateError::Disabled), 0) },
        UpdateState::Idle => v(crate::i18n::trf("Version {0}", &[&current]), 1),
        UpdateState::Checking => v(crate::i18n::tr("Checking for updates\u{2026}").into_owned(), 0),
        UpdateState::UpToDate => v(crate::i18n::trf("Up to date (v{0})", &[&current]), 1),
        UpdateState::NoRelease => v(error_text(&UpdateError::NoRelease), 1),
        UpdateState::Available { ver, url, notes, .. } => UpdateView { notes_url: url.clone(), notes: notes.clone(), ..v(crate::i18n::trf("Version {0} available", &[ver]), 2) },
        UpdateState::Downloading { ver, progress } => {
            UpdateView { progress: f32::from(*progress) / 100.0, ..v(crate::i18n::trf("Downloading {0}\u{2026} {1}%", &[ver, progress]), 0) }
        }
        UpdateState::Ready { ver, .. } => v(crate::i18n::trf("Version {0} ready", &[ver]), 3),
        UpdateState::Installing => v(crate::i18n::tr("Installing\u{2026}").into_owned(), 0),
        UpdateState::RestartRequired => v(crate::i18n::tr("Restarting\u{2026}").into_owned(), 0),
        UpdateState::Error { message, .. } => v(message.clone(), 1),
        UpdateState::Cancelled => v(crate::i18n::tr("Update cancelled").into_owned(), 1),
    }
}

#[cfg(test)]
mod tests;
