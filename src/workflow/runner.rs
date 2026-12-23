//! Runs the jobs of finished recordings, one step at a time on a background thread at low priority, only while nothing
//! else is recording, exporting or running an agent job. The caller polls it on the UI tick; what only the UI thread may
//! do (clipboard, opening a window) comes out as events. Runs live in memory only.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::title::intro_lines;
use super::{Job, Meta, OpenTarget};
use crate::editor::probe::{probe_lenient, MediaInfo};
use crate::i18n::{tr, trf};
use crate::transcript::Busy;

/// What a run has made so far. A step gets a copy and returns it changed, so a failed step leaves the last good one.
#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    /// The recording; never written.
    pub source: PathBuf,
    /// The newest output, the input of the next step.
    pub media: PathBuf,
    pub srt: Option<PathBuf>,
    pub meta: Meta,
    /// Lines for the card about what a step did not do.
    pub notes: Vec<String>,
    /// The user has pressed Continue on the card.
    pub confirmed: bool,
}

/// The work of the steps; tests replace it.
pub trait Exec: Send + Sync {
    /// Runs on the worker thread. An `Err` after `cancel` was set is not reported as a failure.
    fn exec(&self, job: &Job, run: Run, cancel: &AtomicBool, progress: &mut dyn FnMut(f64)) -> Result<Run, String>;
    /// Duration and size of the file the tracker text names.
    fn probe(&self, media: &Path) -> Result<MediaInfo, String> {
        probe_lenient(media)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum RunState {
    Queued,
    Running { step: usize, progress: f64 },
    /// A recording started; the step runs again from the start afterwards.
    Paused { step: usize },
    /// The title card or the narration waits for what the user types: ticket, build, Pass/Fail, note.
    NeedsDetails { step: usize },
    Failed { step: usize, error: String },
    Done,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Copy(String),
    Open(OpenTarget, PathBuf),
    /// State or progress of this run changed.
    Changed(u64),
    /// Every step of this run is done.
    Finished(u64),
}

struct Entry {
    jobs: Vec<Job>,
    /// Index of the next job.
    step: usize,
    run: Run,
    state: RunState,
    /// The Copy step ran: what it read about the file.
    copied: Option<MediaInfo>,
}

/// The step's run, and the file's facts when the step was Copy.
type Made = Result<(Run, Option<MediaInfo>), String>;

struct Running {
    id: u64,
    cancel: Arc<AtomicBool>,
    progress: Arc<Mutex<f64>>,
    handle: JoinHandle<Made>,
}

pub struct Runner {
    exec: Arc<dyn Exec>,
    /// Run `id` is `entries[id - 1]`.
    entries: Vec<Entry>,
    running: Option<Running>,
    closing: bool,
}

impl Runner {
    pub fn new(exec: Arc<dyn Exec>) -> Self {
        Runner { exec, entries: Vec::new(), running: None, closing: false }
    }

    pub fn enqueue(&mut self, jobs: Vec<Job>, source: PathBuf, meta: Meta) -> u64 {
        let run = Run { media: source.clone(), source, srt: None, meta, notes: Vec::new(), confirmed: false };
        let state = if self.closing { RunState::Cancelled } else { RunState::Queued };
        self.entries.push(Entry { jobs, step: 0, run, state, copied: None });
        self.entries.len() as u64
    }

    fn entry(&self, id: u64) -> Option<&Entry> {
        self.entries.get(usize::try_from(id.checked_sub(1)?).ok()?)
    }

    fn entry_mut(&mut self, id: u64) -> Option<&mut Entry> {
        self.entries.get_mut(usize::try_from(id.checked_sub(1)?).ok()?)
    }

    pub fn state(&self, id: u64) -> Option<&RunState> {
        self.entry(id).map(|e| &e.state)
    }

    pub fn run(&self, id: u64) -> Option<&Run> {
        self.entry(id).map(|e| &e.run)
    }

    /// The tracker text of what is typed now; none until the Copy step ran.
    pub fn copy_text(&self, id: u64) -> Option<String> {
        let e = self.entry(id)?;
        Some(tracker_markdown(&e.run, e.copied.as_ref()?))
    }

    /// A step runs or will run without the user doing anything.
    pub fn busy(&self) -> bool {
        self.running.is_some() || self.entries.iter().any(|e| matches!(e.state, RunState::Queued | RunState::Paused { .. }))
    }

    /// The card's Continue button.
    pub fn confirm(&mut self, id: u64, meta: Meta) {
        if let Some(e) = self.entry_mut(id) {
            e.run.meta = meta;
            e.run.confirmed = true;
            if matches!(e.state, RunState::NeedsDetails { .. }) {
                e.state = RunState::Queued;
            }
        }
    }

    /// What the user typed so far: a step that has not started yet reads it.
    pub fn set_meta(&mut self, id: u64, meta: Meta) {
        if let Some(e) = self.entry_mut(id) {
            e.run.meta = meta;
        }
    }

    pub fn retry(&mut self, id: u64) {
        if let Some(e) = self.entry_mut(id).filter(|e| matches!(e.state, RunState::Failed { .. })) {
            e.state = RunState::Queued;
        }
    }

    pub fn cancel(&mut self, id: u64) {
        if let Some(r) = self.running.as_ref().filter(|r| r.id == id) {
            r.cancel.store(true, SeqCst);
        }
        if let Some(e) = self.entry_mut(id).filter(|e| e.state != RunState::Done) {
            e.state = RunState::Cancelled;
        }
    }

    /// Call on the UI tick. A recording cancels the running step; nothing starts while anything in `busy` is true.
    pub fn poll(&mut self, busy: Busy) -> Vec<Event> {
        let mut events = Vec::new();
        self.collect(busy.recording, &mut events);
        if !(self.closing || busy.recording || busy.export || busy.agent_job) {
            self.advance(&mut events);
        }
        events
    }

    /// Pauses or reports the running step and takes in a finished one.
    fn collect(&mut self, recording: bool, events: &mut Vec<Event>) {
        let Some(r) = &self.running else { return };
        let (id, finished) = (r.id, r.handle.is_finished());
        let progress = *r.progress.lock().unwrap_or_else(|e| e.into_inner());
        let cancel = r.cancel.clone();
        let Some(e) = self.entries.get_mut(id as usize - 1) else { return };
        if let RunState::Running { step, progress: shown } = e.state {
            if recording && !finished {
                cancel.store(true, SeqCst);
                e.state = RunState::Paused { step };
                events.push(Event::Changed(id));
            } else if shown != progress {
                e.state = RunState::Running { step, progress };
                events.push(Event::Changed(id));
            }
        }
        if !finished {
            return;
        }
        let Some(r) = self.running.take() else { return };
        let made = r.handle.join().unwrap_or_else(|_| Err(tr("The step failed").into_owned()));
        if e.state == RunState::Cancelled {
            return;
        }
        match made {
            Ok((mut run, copied)) => {
                // Continue may have been pressed while the step ran
                run.meta = std::mem::take(&mut e.run.meta);
                run.confirmed = e.run.confirmed;
                e.run = run;
                e.step += 1;
                e.state = RunState::Queued;
                if let Some(info) = copied {
                    events.push(Event::Copy(tracker_markdown(&e.run, &info)));
                    e.copied = Some(info);
                }
                if e.step == e.jobs.len() {
                    e.state = RunState::Done;
                    events.push(Event::Finished(id));
                }
            }
            // stopped by us, not broken: it runs again
            Err(_) if cancel.load(SeqCst) => e.state = RunState::Paused { step: e.step },
            Err(error) => e.state = RunState::Failed { step: e.step, error },
        }
        events.push(Event::Changed(id));
    }

    /// Goes through the oldest runnable runs until one step is on the worker thread.
    fn advance(&mut self, events: &mut Vec<Event>) {
        while self.running.is_none() {
            let runnable = |e: &Entry| matches!(e.state, RunState::Queued | RunState::Paused { .. });
            let Some(i) = self.entries.iter().position(runnable) else { return };
            let id = i as u64 + 1;
            let e = &mut self.entries[i];
            let step = e.step;
            match e.jobs.get(step).cloned() {
                None => {
                    e.state = RunState::Done;
                    events.push(Event::Finished(id));
                }
                Some(Job::Unsupported) => {
                    e.state = RunState::Failed { step, error: tr("This step needs a newer version").into_owned() };
                }
                Some(Job::Narrate { .. }) if !e.run.confirmed => {
                    e.state = RunState::NeedsDetails { step };
                }
                Some(Job::Encode { title: Some(t), .. }) if t.intro && !e.run.confirmed => {
                    e.state = RunState::NeedsDetails { step };
                }
                Some(Job::Open(target)) => {
                    events.push(Event::Open(target, e.run.media.clone()));
                    e.step += 1;
                    e.state = RunState::Queued;
                    if e.step < e.jobs.len() {
                        continue;
                    }
                    e.state = RunState::Done;
                    events.push(Event::Finished(id));
                }
                Some(job) => match spawn(self.exec.clone(), id, job, e.run.clone()) {
                    Ok(r) => {
                        e.state = RunState::Running { step, progress: 0.0 };
                        self.running = Some(r);
                    }
                    Err(error) => e.state = RunState::Failed { step, error },
                },
            }
            events.push(Event::Changed(id));
        }
    }

    /// The app is closing: nothing starts again and the running step is told to stop.
    pub fn cancel_all(&mut self) {
        self.closing = true;
        for id in 1..=self.entries.len() as u64 {
            self.cancel(id);
        }
    }

    /// Waits at most `limit` for the cancelled step and joins its thread. True when nothing runs any more.
    pub fn join_bounded(&mut self, limit: Duration) -> bool {
        let end = Instant::now() + limit;
        while self.running.as_ref().is_some_and(|r| !r.handle.is_finished()) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(10));
        }
        if self.running.as_ref().is_some_and(|r| r.handle.is_finished()) {
            if let Some(r) = self.running.take() {
                let _ = r.handle.join();
            }
        }
        self.running.is_none()
    }
}

fn spawn(exec: Arc<dyn Exec>, id: u64, job: Job, run: Run) -> Result<Running, String> {
    let cancel = Arc::new(AtomicBool::new(false));
    let progress = Arc::new(Mutex::new(0.0));
    let (c, p) = (cancel.clone(), progress.clone());
    let work = move || -> Made {
        crate::platform::thread::background_priority();
        if job == Job::Copy {
            let info = exec.probe(&run.media)?;
            return Ok((run, Some(info)));
        }
        let mut report = |f: f64| *p.lock().unwrap_or_else(|e| e.into_inner()) = f;
        exec.exec(&job, run, &c, &mut report).map(|run| (run, None))
    };
    let handle = std::thread::Builder::new()
        .name("workflow".into())
        .spawn(work)
        .map_err(|e| format!("{}: {e}", tr("The step failed")))?;
    Ok(Running { id, cancel, progress, handle })
}

/// The text the Copy step puts on the clipboard: what the user typed and which file to attach.
pub fn tracker_markdown(run: &Run, info: &MediaInfo) -> String {
    let name_of = |p: Option<&std::ffi::OsStr>| p.map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    // the title card's lines: ticket, build, result
    let mut lines = intro_lines(&run.meta);
    let title = if run.meta.ticket.trim().is_empty() { name_of(run.source.file_stem()) } else { lines.remove(0) };
    lines.insert(0, format!("**{title}**"));
    let note = run.meta.note.trim();
    if !note.is_empty() {
        lines.push(note.into());
    }
    let s = info.duration_s.max(0.0).round() as u64;
    let time = if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    };
    let size = format!("{:.1}", info.size_bytes as f64 / 1_000_000.0);
    lines.push(trf("File: {0} ({1}, {2} MB)", &[&name_of(run.media.file_name()), &time, &size]));
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow::{Captions, TitleOpts, Verdict};

    fn info(duration_s: f64, size_bytes: u64) -> MediaInfo {
        MediaInfo {
            duration_s,
            width: 64,
            height: 64,
            fps: 30.0,
            fps_num: 30,
            fps_den: 1,
            pix_fmt: "yuv420p".into(),
            vcodec: "h264".into(),
            acodec: Some("aac".into()),
            bit_rate: None,
            size_bytes,
        }
    }

    #[derive(Default)]
    struct Fake {
        /// "<job> <input media>"
        calls: Mutex<Vec<String>>,
        hold: AtomicBool,
        fail_encode: AtomicBool,
    }

    impl Exec for Fake {
        fn exec(&self, job: &Job, mut run: Run, cancel: &AtomicBool, progress: &mut dyn FnMut(f64)) -> Result<Run, String> {
            let kind = match job {
                Job::TrimIdle { .. } => "trim",
                Job::Transcribe => "transcribe",
                Job::Encode { .. } => "encode",
                _ => "other",
            };
            self.calls.lock().unwrap().push(format!("{kind} {}", run.media.display()));
            progress(0.5);
            while self.hold.load(SeqCst) && !cancel.load(SeqCst) {
                std::thread::sleep(Duration::from_millis(2));
            }
            if cancel.load(SeqCst) {
                return Err("cancelled".into());
            }
            if kind == "encode" && self.fail_encode.load(SeqCst) {
                return Err("boom".into());
            }
            run.media = PathBuf::from(format!("{}+{kind}", run.media.display()));
            Ok(run)
        }
        fn probe(&self, _media: &Path) -> Result<MediaInfo, String> {
            Ok(info(65.4, 2_340_000))
        }
    }

    const TRIM: Job = Job::TrimIdle { keep_s: 3.0 };
    const ENCODE: Job = Job::Encode { limit_mb: Some(5), title: None };
    const REC: Busy = Busy { recording: true, export: false, agent_job: false };

    fn setup() -> (Arc<Fake>, Runner) {
        let f = Arc::new(Fake::default());
        (f.clone(), Runner::new(f))
    }

    fn add(r: &mut Runner, jobs: &[Job], source: &str) -> u64 {
        r.enqueue(jobs.to_vec(), source.into(), Meta::default())
    }

    fn calls(f: &Fake) -> Vec<String> {
        f.calls.lock().unwrap().clone()
    }

    /// Polls with `busy` until `done`; returns every event.
    fn until(r: &mut Runner, busy: Busy, done: impl Fn(&Runner) -> bool) -> Vec<Event> {
        let end = Instant::now() + Duration::from_secs(5);
        let mut all = Vec::new();
        loop {
            all.extend(r.poll(busy));
            if done(r) {
                return all;
            }
            assert!(Instant::now() < end, "timed out");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn drain(r: &mut Runner) -> Vec<Event> {
        until(r, Busy::default(), |r| !r.busy())
    }

    fn started(r: &mut Runner, f: &Fake, n: usize) {
        until(r, Busy::default(), |_| calls(f).len() == n);
    }

    #[test]
    fn runs_one_at_a_time_in_order() {
        let (f, mut r) = setup();
        f.hold.store(true, SeqCst);
        let a = add(&mut r, &[TRIM, ENCODE], "a");
        let b = add(&mut r, &[TRIM], "b");
        assert!(r.busy());
        started(&mut r, &f, 1);
        until(&mut r, Busy::default(), |r| r.state(a) == Some(&RunState::Running { step: 0, progress: 0.5 }));
        assert_eq!(r.state(b), Some(&RunState::Queued));
        assert_eq!(calls(&f), ["trim a"]);
        f.hold.store(false, SeqCst);
        let events = drain(&mut r);
        assert_eq!(calls(&f), ["trim a", "encode a+trim", "trim b"]);
        assert!(events.contains(&Event::Finished(a)) && events.contains(&Event::Finished(b)));
        assert_eq!(r.state(a), Some(&RunState::Done));
        assert_eq!(r.run(a).unwrap().media, Path::new("a+trim+encode"));
        assert_eq!(r.run(a).unwrap().source, Path::new("a"));
    }

    #[test]
    fn recording_pauses_and_reruns_the_step() {
        let (f, mut r) = setup();
        f.hold.store(true, SeqCst);
        let a = add(&mut r, &[TRIM, ENCODE], "a");
        started(&mut r, &f, 1);
        r.poll(REC);
        assert_eq!(r.state(a), Some(&RunState::Paused { step: 0 }));
        until(&mut r, REC, |r| r.running.is_none());
        r.poll(REC);
        assert_eq!(r.state(a), Some(&RunState::Paused { step: 0 }), "not a failure");
        assert_eq!(calls(&f).len(), 1, "must not restart during the recording");
        f.hold.store(false, SeqCst);
        drain(&mut r);
        assert_eq!(calls(&f), ["trim a", "trim a", "encode a+trim"]);
    }

    #[test]
    fn waits_while_export_or_agent_job() {
        let (f, mut r) = setup();
        let a = add(&mut r, &[TRIM], "a");
        for busy in [REC, Busy { export: true, ..Busy::default() }, Busy { agent_job: true, ..Busy::default() }] {
            assert!(r.poll(busy).is_empty(), "{busy:?}");
            assert_eq!(r.state(a), Some(&RunState::Queued));
        }
        assert!(calls(&f).is_empty());
        drain(&mut r);
        assert_eq!(calls(&f), ["trim a"]);
    }

    #[test]
    fn failure_keeps_outputs_and_retry_resumes_there() {
        let (f, mut r) = setup();
        f.fail_encode.store(true, SeqCst);
        let a = add(&mut r, &[TRIM, ENCODE], "a");
        drain(&mut r);
        assert_eq!(r.state(a), Some(&RunState::Failed { step: 1, error: "boom".into() }));
        assert_eq!(r.run(a).unwrap().media, Path::new("a+trim"));
        assert!(!r.busy());
        f.fail_encode.store(false, SeqCst);
        r.retry(a);
        drain(&mut r);
        assert_eq!(calls(&f), ["trim a", "encode a+trim", "encode a+trim"]);
        assert_eq!(r.state(a), Some(&RunState::Done));
    }

    #[test]
    fn intro_waits_for_confirm() {
        let (f, mut r) = setup();
        let card = Job::Encode { limit_mb: None, title: Some(TitleOpts { intro: true, captions: Captions::Off }) };
        let a = add(&mut r, &[TRIM, card], "a");
        drain(&mut r);
        assert_eq!(r.state(a), Some(&RunState::NeedsDetails { step: 1 }));
        assert_eq!(calls(&f), ["trim a"]);
        r.confirm(a, Meta { ticket: "AB-1".into(), ..Meta::default() });
        drain(&mut r);
        assert_eq!(r.state(a), Some(&RunState::Done));
        assert_eq!(r.run(a).unwrap().meta.ticket, "AB-1");
        assert_eq!(calls(&f), ["trim a", "encode a+trim"]);
    }

    #[test]
    fn set_meta_reaches_a_later_step() {
        let (_f, mut r) = setup();
        let a = add(&mut r, &[TRIM, Job::Copy], "a");
        r.set_meta(a, Meta { ticket: "AB-2".into(), ..Meta::default() });
        let events = drain(&mut r);
        assert_eq!(r.run(a).unwrap().meta.ticket, "AB-2");
        assert!(events.iter().any(|e| matches!(e, Event::Copy(t) if t.contains("AB-2"))), "{events:?}");
    }

    #[test]
    fn a_paused_run_can_still_be_cancelled() {
        let (f, mut r) = setup();
        f.hold.store(true, SeqCst);
        let a = add(&mut r, &[TRIM], "a");
        started(&mut r, &f, 1);
        r.poll(REC);
        r.cancel(a);
        f.hold.store(false, SeqCst);
        drain(&mut r);
        assert_eq!(r.state(a), Some(&RunState::Cancelled));
        assert_eq!(calls(&f).len(), 1);
    }

    #[test]
    fn closing_cancels_and_joins() {
        let (f, mut r) = setup();
        f.hold.store(true, SeqCst);
        let a = add(&mut r, &[TRIM], "a");
        let b = add(&mut r, &[TRIM], "b");
        started(&mut r, &f, 1);
        r.cancel_all();
        assert!(r.join_bounded(Duration::from_secs(2)));
        r.poll(Busy::default());
        assert_eq!((r.state(a), r.state(b), r.busy()), (Some(&RunState::Cancelled), Some(&RunState::Cancelled), false));
        assert_eq!(calls(&f).len(), 1);
    }

    #[test]
    fn unsupported_step_fails() {
        let (_f, mut r) = setup();
        let a = add(&mut r, &[Job::Unsupported], "a");
        drain(&mut r);
        assert_eq!(r.state(a), Some(&RunState::Failed { step: 0, error: "This step needs a newer version".into() }));
    }

    #[test]
    fn copy_and_open_are_events_with_the_latest_media() {
        let (_f, mut r) = setup();
        let a = add(&mut r, &[TRIM, Job::Copy, Job::Open(OpenTarget::Folder)], "/v/a");
        let events = drain(&mut r);
        let copied: Vec<&String> = events.iter().filter_map(|e| if let Event::Copy(t) = e { Some(t) } else { None }).collect();
        assert_eq!(copied, ["**a**\nFile: a+trim (1:05, 2.3 MB)"]);
        assert!(events.contains(&Event::Open(OpenTarget::Folder, "/v/a+trim".into())), "{events:?}");
        assert!(events.contains(&Event::Finished(a)));
    }

    #[test]
    fn markdown_has_title_result_note_file() {
        let meta = Meta { ticket: "AB-1".into(), build: "1.2".into(), verdict: Some(Verdict::Fail), note: " broke \n".into() };
        let run = Run {
            source: "/v/rec.mp4".into(),
            media: "/v/rec_shared.mp4".into(),
            srt: None,
            meta,
            notes: Vec::new(),
            confirmed: true,
        };
        assert_eq!(
            tracker_markdown(&run, &info(3725.0, 12_000_000)),
            "**AB-1**\nBuild: 1.2\nResult: Fail\nbroke\nFile: rec_shared.mp4 (1:02:05, 12.0 MB)"
        );
        let blank = Run { meta: Meta::default(), ..run };
        assert_eq!(tracker_markdown(&blank, &info(5.0, 500_000)), "**rec**\nFile: rec_shared.mp4 (0:05, 0.5 MB)");
    }
}
