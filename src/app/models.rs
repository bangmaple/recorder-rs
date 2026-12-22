//! The Whisper model download state: one download at a time on a worker, what the pages show for a model. No toolkit:
//! the front end delivers the outcome back to its own thread. Nothing here touches the network itself: the downloader
//! is a parameter (tests inject a fake; the app passes `subtitles::download_model`).

use crate::editor::output_ui::{self, ModelStatus, OutputPage};
use crate::editor::session::Session;
use crate::editor::subtitles::{self, ModelChoice};
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

pub use super::dialogs::Spawner;

/// How a download ended, on the worker; `Downloads::finish` applies it on the UI thread.
pub struct Finished {
    pub choice: ModelChoice,
    pub cancelled: bool,
    pub result: Result<PathBuf, String>,
}

/// What the settings page shows for a model.
#[derive(Clone, Debug, PartialEq)]
pub struct ModelView {
    /// 0 not downloaded, 1 downloading, 2 on disk, 3 the download failed.
    pub state: i32,
    pub status: String,
    pub model_lock: String,
    pub language_lock: String,
}

#[derive(Debug, PartialEq)]
pub enum Start {
    Started,
    /// Downloads are not allowed now; the reason. Nothing changed.
    Blocked(String),
    /// Nothing is running for this call: another download runs, the model is on disk, or the worker did not start.
    Refused,
}

/// The one download that is running (the guard against a second one): which model, and its cancel flag.
struct Running {
    choice: ModelChoice,
    cancel: Arc<AtomicBool>,
    /// True until the worker has stopped (cleared by the worker itself, so it also works with no event loop left:
    /// closing the app waits on it).
    working: Arc<AtomicBool>,
}

pub struct Downloads {
    running: Option<Running>,
    /// The last failed download (not a cancelled one), shown for its model until the next attempt.
    error: Option<(ModelChoice, String)>,
    /// Both models on disk as last looked at (`recheck`): a stat on every editor refresh would be needless disk work.
    status: [ModelStatus; 5],
    /// Bytes of the running download so far (`None` until the first report).
    progress: Option<u64>,
}

impl Default for Downloads {
    fn default() -> Self {
        Downloads { running: None, error: None, status: [ModelStatus::Missing; 5], progress: None }
    }
}

fn slot(c: ModelChoice) -> usize {
    output_ui::model_to_index(c) as usize
}

impl Downloads {
    /// Looks at the model folder again (two stats). Called when the folder can have changed: a session opens, a pick on
    /// the page, a download ends.
    pub fn recheck(&mut self, folder: &Path) {
        self.status = subtitles::ALL.map(|c| output_ui::model_status(folder, c));
    }

    /// `choice` as last looked at: on disk, downloading now, and its last failure.
    pub fn state_of(&self, choice: ModelChoice) -> (ModelStatus, bool, Option<&str>) {
        let downloading = self.running.as_ref().is_some_and(|r| r.choice == choice);
        let error = self.error.as_ref().filter(|(e, _)| *e == choice).map(|(_, e)| e.as_str());
        (self.status[slot(choice)], downloading, error)
    }

    /// The editor's two panels for `s`, with its model's status, download and error.
    pub fn page(&self, s: &Session) -> OutputPage {
        let (status, downloading, error) = self.state_of(s.sub_model);
        output_ui::page_of(s, status, downloading, error)
    }

    /// The settings page for `choice`; `no_whisper` is why every transcript control is greyed (empty: they are not).
    pub fn view(&self, choice: ModelChoice, no_whisper: &'static str) -> ModelView {
        let (st, downloading, error) = self.state_of(choice);
        let state = if downloading { 1 } else if st != ModelStatus::Missing { 2 } else if error.is_some() { 3 } else { 0 };
        let mut status = match (downloading, self.progress) {
            (true, Some(b)) => crate::i18n::trf("Downloading\u{2026} {0} %", &[&(b.saturating_mul(100) / choice.bytes().max(1)).min(99)]), // tr
            _ => output_ui::status_text(st, downloading, error),
        };
        if choice.unverified() {
            status = format!("{status} \u{b7} {}", crate::i18n::tr("not verified yet")); // tr
        }
        ModelView {
            state,
            status,
            model_lock: crate::i18n::tr(no_whisper).into_owned(),
            language_lock: if choice.english_only() { crate::i18n::tr(output_ui::ENGLISH_ONLY).into_owned() } else { String::new() },
        }
    }

    /// Downloads `choice` with `downloader` on a worker; `deliver` gets the outcome on that worker and must hand it to
    /// `finish` on the UI thread. Nothing starts when `blocked`, while another download runs (the guard), and when the
    /// model is on disk already. The guard is released by `finish`, or here when the worker could not be started; a
    /// panicking downloader still reaches `deliver`.
    pub fn start(
        &mut self,
        folder: &Path,
        choice: ModelChoice,
        blocked: Option<String>,
        downloader: impl FnOnce(ModelChoice, &AtomicBool) -> Result<PathBuf, String> + Send + 'static,
        spawn: Spawner,
        deliver: impl FnOnce(Finished) + Send + 'static,
    ) -> Start {
        if let Some(why) = blocked {
            return Start::Blocked(why);
        }
        self.recheck(folder);
        if self.running.is_some() || self.status[slot(choice)] != ModelStatus::Missing {
            return Start::Refused;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let working = Arc::new(AtomicBool::new(true));
        self.running = Some(Running { choice, cancel: cancel.clone(), working: working.clone() });
        self.error = None;
        self.progress = None;
        let job = Box::new(move || {
            let result = std::panic::catch_unwind(AssertUnwindSafe(|| downloader(choice, &cancel)))
                .unwrap_or_else(|_| Err(crate::i18n::tr("the download stopped unexpectedly").into_owned()));
            working.store(false, Ordering::SeqCst);
            deliver(Finished { choice, cancelled: cancel.load(Ordering::SeqCst), result });
        });
        match spawn(job) {
            Ok(()) => Start::Started,
            Err(e) => {
                self.finish(folder, Finished { choice, cancelled: false, result: Err(crate::i18n::trf("cannot start the download: {0}", &[&e])) });
                Start::Refused
            }
        }
    }

    /// A download ended: the guard is released and a failure (not a cancel) is remembered for its model.
    pub fn finish(&mut self, folder: &Path, done: Finished) {
        self.running = None;
        self.progress = None;
        self.error = match done.result {
            Err(e) if !done.cancelled => Some((done.choice, e)),
            _ => None,
        };
        self.recheck(folder);
    }

    /// Removes the model file, unless that model is downloading.
    pub fn delete(&mut self, folder: &Path, choice: ModelChoice) -> Result<(), String> {
        if self.state_of(choice).1 {
            return Ok(());
        }
        let removed = subtitles::delete_model(folder, choice);
        self.recheck(folder);
        removed
    }

    /// Asks the running download to stop. It stays "running" until the worker has stopped (`finish`), so a new download
    /// cannot start under the dying one.
    pub fn cancel(&mut self) {
        if let Some(r) = &self.running {
            r.cancel.store(true, Ordering::SeqCst);
        }
    }

    /// The running download reported `bytes`.
    pub fn set_progress(&mut self, bytes: u64) {
        self.progress = Some(bytes);
    }

    /// The running download's `(cancel flag, still working flag)`, for closing the app.
    pub fn job(&self) -> Option<(Arc<AtomicBool>, Arc<AtomicBool>)> {
        self.running.as_ref().map(|r| (r.cancel.clone(), r.working.clone()))
    }
}

/// The model Select entries as (`value`, label): "name · tier · N MiB".
pub fn model_items() -> Vec<(&'static str, String)> {
    subtitles::ALL
        .iter()
        .map(|c| (c.name(), format!("{} \u{b7} {} \u{b7} {} MiB", c.name(), crate::i18n::tr(c.tier()), (c.bytes() + (1 << 19)) >> 20)))
        .collect()
}

/// Passes at most one report per `every` on to `apply` (the first one always); worker side.
pub fn throttled(apply: impl Fn(u64) + Send + Sync, every: Duration) -> impl Fn(u64) + Send + Sync {
    let last = std::sync::Mutex::new(None::<std::time::Instant>);
    move |b| {
        let mut l = last.lock().unwrap_or_else(|e| e.into_inner());
        if l.is_none_or(|t| t.elapsed() >= every) {
            *l = Some(std::time::Instant::now());
            apply(b);
        }
    }
}

pub type Downloader = fn(ModelChoice, &AtomicBool, &dyn Fn(u64)) -> Result<PathBuf, String>;

/// A downloader for `Downloads::start` with progress: `dl`'s reports are throttled (5 per second) before `apply` gets
/// them.
pub fn download_via(dl: Downloader, apply: impl Fn(u64) + Send + Sync + 'static) -> impl FnOnce(ModelChoice, &AtomicBool) -> Result<PathBuf, String> + Send + 'static {
    let sink = throttled(apply, Duration::from_millis(200));
    move |m, c| dl(m, c, &sink)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::sync::mpsc;

    thread_local! {
        /// Jobs the test spawner was given and has not run yet (each test is its own thread).
        static JOBS: RefCell<Vec<Box<dyn FnOnce() + Send>>> = const { RefCell::new(Vec::new()) };
    }

    fn defer(job: Box<dyn FnOnce() + Send>) -> Result<(), String> {
        JOBS.with(|j| j.borrow_mut().push(job));
        Ok(())
    }

    fn refuse(_job: Box<dyn FnOnce() + Send>) -> Result<(), String> {
        Err("no threads left".into())
    }

    fn thread(job: Box<dyn FnOnce() + Send>) -> Result<(), String> {
        std::thread::Builder::new().spawn(job).map(drop).map_err(|e| e.to_string())
    }

    fn run_deferred() -> usize {
        let jobs = JOBS.with(|j| std::mem::take(&mut *j.borrow_mut()));
        let n = jobs.len();
        jobs.into_iter().for_each(|j| j());
        n
    }

    /// A folder of its own, optionally with a complete-looking model of `choice` in it.
    fn folder(tag: &str, with: Option<ModelChoice>) -> PathBuf {
        let d = std::env::temp_dir().join(format!("app_models_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        if let Some(c) = with {
            std::fs::File::create(d.join(c.file_name())).unwrap().set_len(c.bytes()).unwrap();
        }
        d
    }

    type Outcome = Result<PathBuf, String>;

    const M: ModelChoice = ModelChoice::TinyEn;

    fn start(d: &mut Downloads, dir: &Path, m: ModelChoice, dl: impl FnOnce(ModelChoice, &AtomicBool) -> Outcome + Send + 'static, spawn: Spawner) -> mpsc::Receiver<Finished> {
        let (tx, rx) = mpsc::channel();
        d.start(dir, m, None, dl, spawn, move |f| {
            let _ = tx.send(f);
        });
        rx
    }

    fn fail(_: ModelChoice, _: &AtomicBool) -> Outcome {
        Err("boom".into())
    }

    fn never(_: ModelChoice, _: &AtomicBool) -> Outcome {
        panic!("the downloader must not run");
    }

    fn done(d: &mut Downloads, dir: &Path, rx: &mpsc::Receiver<Finished>) {
        d.finish(dir, rx.try_recv().unwrap_or_else(|e| panic!("no outcome: {e}")));
    }

    fn downloading(d: &Downloads) -> bool {
        d.view(M, "").state == 1
    }

    fn status(d: &Downloads, m: ModelChoice) -> String {
        d.view(m, "").status
    }

    #[test]
    fn a_download_cannot_start_twice_and_the_guard_is_released_by_finish() {
        let (dir, mut d) = (folder("twice", None), Downloads::default());
        let rx = start(&mut d, &dir, M, fail, defer);
        assert!(downloading(&d));
        assert_eq!(status(&d, M), "Downloading\u{2026}");
        // a second click while the first runs: refused (the downloader would panic if it ran)
        let rx2 = start(&mut d, &dir, M, never, defer);
        assert_eq!(run_deferred(), 1, "one worker only");
        assert!(rx2.try_recv().is_err());
        done(&mut d, &dir, &rx);
        assert!(!downloading(&d));
        assert_eq!(status(&d, M), "Download failed: boom");
        // the guard is free again; a new attempt clears the old error
        let _rx = start(&mut d, &dir, M, fail, defer);
        assert!(downloading(&d));
        assert_eq!(status(&d, M), "Downloading\u{2026}");
        assert_eq!(run_deferred(), 1);
    }

    #[test]
    fn the_guard_is_released_on_every_way_a_download_can_end() {
        let (dir, mut d) = (folder("exits", None), Downloads::default());
        // success
        let ok = |_: ModelChoice, _: &AtomicBool| -> Outcome { Ok(PathBuf::from("x")) };
        let rx = start(&mut d, &dir, M, ok, defer);
        run_deferred();
        done(&mut d, &dir, &rx);
        assert!(!downloading(&d));
        // an error
        let rx = start(&mut d, &dir, M, fail, defer);
        run_deferred();
        done(&mut d, &dir, &rx);
        assert!(!downloading(&d));
        // a panic in the downloader still delivers an outcome
        let boom = |_: ModelChoice, _: &AtomicBool| -> Outcome { panic!("curl blew up") };
        let rx = start(&mut d, &dir, M, boom, defer);
        assert!(downloading(&d));
        run_deferred();
        done(&mut d, &dir, &rx);
        assert!(!downloading(&d));
        assert_eq!(status(&d, M), "Download failed: the download stopped unexpectedly");
        // the worker cannot be started
        let rx = start(&mut d, &dir, M, never, refuse);
        assert!(!downloading(&d), "a refused spawn left the guard set");
        assert_eq!(status(&d, M), "Download failed: cannot start the download: no threads left");
        assert!(rx.try_recv().is_err());
        // and after all of that a download still starts
        let _rx = start(&mut d, &dir, M, fail, defer);
        assert!(downloading(&d));
        assert_eq!(run_deferred(), 1);
    }

    #[test]
    fn nothing_is_downloaded_while_the_model_is_on_disk() {
        let (dir, mut d) = (folder("present", Some(M)), Downloads::default());
        let rx = start(&mut d, &dir, M, never, defer);
        assert_eq!(run_deferred(), 0, "no worker was started");
        assert!(rx.try_recv().is_err());
        assert!(!downloading(&d));
        assert_eq!(d.view(M, "").state, 2);
        assert!(status(&d, M).starts_with("Ready ("), "{}", status(&d, M));
        // the other model is not on disk: it can be downloaded
        let _rx = start(&mut d, &dir, ModelChoice::BaseEn, fail, defer);
        assert_eq!(run_deferred(), 1);
    }

    #[test]
    fn cancel_stops_the_worker_and_the_status_returns_to_not_downloaded() {
        let (dir, mut d) = (folder("cancel", None), Downloads::default());
        // a downloader that waits for the flag like the real one polls it
        let wait = |_: ModelChoice, cancel: &AtomicBool| -> Outcome {
            for _ in 0..100 {
                if cancel.load(Ordering::SeqCst) {
                    return Err("download cancelled".into());
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err("never cancelled".into())
        };
        let rx = start(&mut d, &dir, M, wait, thread);
        assert!(downloading(&d));
        d.cancel();
        let f = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap_or_else(|e| panic!("worker did not stop: {e}"));
        // until the worker is confirmed gone a second download is refused
        assert!(downloading(&d));
        d.finish(&dir, f);
        assert!(!downloading(&d));
        assert_eq!(status(&d, M), "Not downloaded", "a cancel is not an error");
        // cancelling with nothing running does nothing
        d.cancel();
    }

    #[test]
    fn only_the_quantised_model_says_it_is_not_verified() {
        let d = Downloads::default();
        for m in subtitles::ALL {
            assert_eq!(status(&d, m).contains("not verified yet"), m == ModelChoice::TurboQ5, "{m:?}: {}", status(&d, m));
        }
    }

    #[test]
    fn a_failure_is_shown_for_its_own_model_only() {
        let (dir, mut d) = (folder("owner", None), Downloads::default());
        let rx = start(&mut d, &dir, M, fail, defer);
        run_deferred();
        done(&mut d, &dir, &rx);
        assert_eq!(status(&d, M), "Download failed: boom");
        assert_eq!(status(&d, ModelChoice::BaseEn), "Not downloaded");
        assert_eq!(status(&d, M), "Download failed: boom");
    }

    #[test]
    fn blocked_start_reports_the_reason_and_starts_nothing() {
        let (dir, mut d) = (folder("blocked", None), Downloads::default());
        let started = d.start(&dir, M, Some("updating".into()), never, defer, |_| {});
        assert_eq!(started, Start::Blocked("updating".into()));
        assert!(d.job().is_none());
        assert_eq!(run_deferred(), 0);
    }
}
