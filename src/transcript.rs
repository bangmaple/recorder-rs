//! Automatic transcript after a recording: a queue of at most three videos and one background worker that runs the
//! local whisper model at below-normal priority, only while nothing else is recording, exporting or running an agent
//! job. It never downloads a model and never overwrites a file. The caller polls it on the UI tick.

use crate::editor::flow::claim_srt;
use crate::editor::output_ui::model_present_in;
use crate::editor::probe::{probe_lenient as probe, MediaInfo};
use crate::editor::subtitles::{effective_language, model_dir, transcribe, transcribe_with_progress, ModelChoice};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Recordings shorter than this are not worth a transcript.
pub const MIN_SECONDS: f64 = 2.0;
pub const MAX_QUEUE: usize = 3;
pub const HINT_MODEL: &str = "Transcript skipped: model not downloaded (Settings > General > Transcript model)";
pub const FAILED: &str = "Transcript failed";

/// What the app is doing right now; any of these keeps a transcript from starting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Busy {
    pub recording: bool,
    pub export: bool,
    pub agent_job: bool,
}

/// The programs and files the worker touches; tests replace them.
pub trait Deps: Send + Sync {
    /// The chosen transcript model, when it is already on disk, and the language whisper gets.
    fn model(&self) -> Option<(PathBuf, String)>;
    fn probe(&self, video: &Path) -> Result<MediaInfo, String>;
    fn claim_srt(&self, video: &Path) -> Result<PathBuf, String>;
    fn transcribe(&self, video: &Path, model: &Path, language: &str, use_gpu: bool, srt: &Path, cancel: &AtomicBool) -> Result<(), String>;
    /// `transcribe` reporting `0..=1`; an engine with nothing to report leaves `progress` alone.
    #[allow(clippy::too_many_arguments)]
    fn transcribe_with_progress(&self, video: &Path, model: &Path, language: &str, use_gpu: bool, srt: &Path, cancel: &AtomicBool, progress: &mut dyn FnMut(f64)) -> Result<(), String> {
        let _ = progress;
        self.transcribe(video, model, language, use_gpu, srt, cancel)
    }
}

pub struct Real;

static CHOICE: std::sync::Mutex<Option<(ModelChoice, String)>> = std::sync::Mutex::new(None);

/// The user's `transcript_model` / `transcript_language` (the UI sets them whenever the settings change).
pub fn set_choice(m: ModelChoice, language: &str) {
    *CHOICE.lock().unwrap_or_else(|e| e.into_inner()) = Some((m, language.to_string()));
}

pub fn choice() -> (ModelChoice, String) {
    CHOICE.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or((ModelChoice::TinyEn, "auto".into()))
}

/// The chosen model's file in `dir` with the language whisper gets; `None` when that model is missing (never another
/// model instead: results would differ).
pub fn pick_model(dir: &Path, m: ModelChoice, language: &str) -> Option<(PathBuf, String)> {
    model_present_in(dir, m).map(|p| (p, effective_language(m, language).to_string()))
}

impl Deps for Real {
    fn model(&self) -> Option<(PathBuf, String)> {
        let (m, lang) = choice();
        pick_model(&model_dir(), m, &lang)
    }
    fn probe(&self, video: &Path) -> Result<MediaInfo, String> {
        probe(video)
    }
    fn claim_srt(&self, video: &Path) -> Result<PathBuf, String> {
        claim_srt(video)
    }
    fn transcribe(&self, video: &Path, model: &Path, language: &str, use_gpu: bool, srt: &Path, cancel: &AtomicBool) -> Result<(), String> {
        transcribe(video, model, language, use_gpu, srt, cancel)
    }
    fn transcribe_with_progress(&self, video: &Path, model: &Path, language: &str, use_gpu: bool, srt: &Path, cancel: &AtomicBool, progress: &mut dyn FnMut(f64)) -> Result<(), String> {
        transcribe_with_progress(video, model, language, use_gpu, srt, cancel, progress)
    }
}

pub enum Outcome {
    /// The file name of the new transcript.
    Saved(String),
    Failed,
    Skipped,
    Cancelled,
}

struct Running {
    path: PathBuf,
    cancel: Arc<AtomicBool>,
    handle: JoinHandle<Outcome>,
}

pub struct Transcriber {
    deps: Arc<dyn Deps>,
    queue: VecDeque<PathBuf>,
    running: Option<Running>,
    hint_shown: bool,
    closing: bool,
}

/// Writes a new `<stem>[_N].srt` next to `video`. Short and silent videos, and a missing model, are skipped.
pub fn transcribe_sidecar(deps: &dyn Deps, video: &Path, cancel: &AtomicBool) -> Outcome {
    transcribe_sidecar_with_progress(deps, video, cancel, &mut |_| {})
}

/// `transcribe_sidecar` reporting how far the engine is (it restarts at 0 for the CPU retry).
pub fn transcribe_sidecar_with_progress(deps: &dyn Deps, video: &Path, cancel: &AtomicBool, progress: &mut dyn FnMut(f64)) -> Outcome {
    let Ok(info) = deps.probe(video) else { return Outcome::Skipped };
    if info.duration_s < MIN_SECONDS || info.acodec.is_none() {
        return Outcome::Skipped;
    }
    if cancel.load(SeqCst) {
        return Outcome::Cancelled;
    }
    let Some((model, lang)) = deps.model() else { return Outcome::Skipped };
    let Ok(srt) = deps.claim_srt(video) else { return Outcome::Failed };
    // GPU first; a machine without a usable GPU for whisper gets one more try on the CPU (a cancel is not retried)
    let mut made = deps.transcribe_with_progress(video, &model, &lang, true, &srt, cancel, progress);
    if made.is_err() && !cancel.load(SeqCst) {
        made = deps.transcribe_with_progress(video, &model, &lang, false, &srt, cancel, progress);
    }
    match made {
        Ok(()) => Outcome::Saved(srt.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()),
        Err(_) => {
            // the name was claimed with create_new above, so whatever is there is this job's own partial file
            let _ = std::fs::remove_file(&srt);
            if cancel.load(SeqCst) { Outcome::Cancelled } else { Outcome::Failed }
        }
    }
}

impl Transcriber {
    pub fn new(deps: Arc<dyn Deps>) -> Self {
        Transcriber { deps, queue: VecDeque::new(), running: None, hint_shown: false, closing: false }
    }

    pub fn queued(&self) -> usize {
        self.queue.len()
    }

    pub fn is_running(&self) -> bool {
        self.running.is_some()
    }

    fn trim(&mut self) {
        while self.queue.len() > MAX_QUEUE {
            self.queue.pop_front();
        }
    }

    /// Queues a finished recording: one entry per recording, the oldest dropped beyond `MAX_QUEUE`.
    pub fn enqueue(&mut self, video: PathBuf) {
        if self.closing || self.queue.contains(&video) || self.running.as_ref().is_some_and(|r| r.path == video) {
            return;
        }
        self.queue.push_back(video);
        self.trim();
    }

    /// Drops a waiting video: someone else makes its transcript.
    pub fn forget(&mut self, video: &Path) {
        self.queue.retain(|p| p != video);
    }

    /// Call on the UI tick. Returns status lines to show. Cancels a running job while a recording is in progress (it
    /// goes back to the front of the queue), collects a finished one, and starts the next only when nothing is busy.
    pub fn poll(&mut self, busy: Busy) -> Vec<String> {
        // jobs this queue does not own (the editor's, an agent's) stand still meanwhile
        crate::editor::subtitles::set_recording(busy.recording);
        let mut lines = Vec::new();
        if let Some(r) = &self.running {
            if busy.recording {
                r.cancel.store(true, SeqCst);
            }
            if r.handle.is_finished() {
                if let Some(r) = self.running.take() {
                    match r.handle.join().unwrap_or(Outcome::Failed) {
                        Outcome::Saved(name) => lines.push(format!("Transcript saved {name}")),
                        Outcome::Failed => lines.push(FAILED.into()),
                        Outcome::Skipped => {}
                        Outcome::Cancelled if !self.closing => {
                            self.queue.push_front(r.path);
                            self.trim();
                        }
                        Outcome::Cancelled => {}
                    }
                }
            }
        }
        if self.running.is_some() || self.closing || busy.recording || busy.export || busy.agent_job {
            return lines;
        }
        while let Some(path) = self.queue.pop_front() {
            if self.deps.model().is_none() {
                if !std::mem::replace(&mut self.hint_shown, true) {
                    lines.push(HINT_MODEL.into());
                }
                continue;
            }
            let cancel = Arc::new(AtomicBool::new(false));
            let (deps, c, p) = (self.deps.clone(), cancel.clone(), path.clone());
            match std::thread::Builder::new().name("auto-transcript".into()).spawn(move || transcribe_sidecar(&*deps, &p, &c)) {
                Ok(handle) => self.running = Some(Running { path, cancel, handle }),
                Err(_) => lines.push(FAILED.into()),
            }
            break;
        }
        lines
    }

    /// The app is closing: nothing starts again, the queue is dropped, the running job is told to stop.
    pub fn cancel_all(&mut self) {
        self.closing = true;
        self.queue.clear();
        if let Some(r) = &self.running {
            r.cancel.store(true, SeqCst);
        }
    }

    /// Waits at most `limit` for the cancelled job and joins its thread. True when nothing runs any more.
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Mutex;

    fn info(seconds: f64, audio: bool) -> MediaInfo {
        MediaInfo {
            duration_s: seconds,
            width: 64,
            height: 64,
            fps: 30.0,
            fps_num: 30,
            fps_den: 1,
            pix_fmt: "yuv420p".into(),
            vcodec: "h264".into(),
            acodec: audio.then(|| "aac".to_string()),
            bit_rate: None,
            size_bytes: 1,
        }
    }

    #[derive(Default)]
    struct Fake {
        no_model: AtomicBool,
        infos: Mutex<HashMap<String, MediaInfo>>,
        calls: Mutex<Vec<String>>,
        hold: AtomicBool,
        ignore_cancel: AtomicBool,
        fail_gpu: AtomicBool,
        fail_all: AtomicBool,
        partial: AtomicBool,
        started: AtomicUsize,
    }

    impl Deps for Fake {
        fn model(&self) -> Option<(PathBuf, String)> {
            (!self.no_model.load(SeqCst)).then(|| (PathBuf::from("m.bin"), "auto".to_string()))
        }
        fn probe(&self, v: &Path) -> Result<MediaInfo, String> {
            let name = v.file_name().unwrap().to_string_lossy().into_owned();
            Ok(self.infos.lock().unwrap().get(&name).cloned().unwrap_or_else(|| info(10.0, true)))
        }
        fn claim_srt(&self, v: &Path) -> Result<PathBuf, String> {
            claim_srt(v)
        }
        fn transcribe(&self, v: &Path, _m: &Path, lang: &str, gpu: bool, srt: &Path, cancel: &AtomicBool) -> Result<(), String> {
            self.calls.lock().unwrap().push(format!("{}:{lang}:{gpu}", v.file_name().unwrap().to_string_lossy()));
            self.started.fetch_add(1, SeqCst);
            crate::editor::subtitles::transcribe_args(v, _m, lang, gpu, srt)?; // the real validation
            if self.partial.load(SeqCst) {
                std::fs::write(srt, "partial").unwrap();
            }
            while self.hold.load(SeqCst) && (self.ignore_cancel.load(SeqCst) || !cancel.load(SeqCst)) {
                std::thread::sleep(Duration::from_millis(2));
            }
            if cancel.load(SeqCst) {
                return Err("cancelled".into());
            }
            if self.fail_all.load(SeqCst) || (gpu && self.fail_gpu.load(SeqCst)) {
                return Err("boom".into());
            }
            std::fs::write(srt, "1\n00:00:00,000 --> 00:00:01,000\nhi\n").unwrap();
            Ok(())
        }
    }

    struct Dir(PathBuf);
    impl Dir {
        fn new(tag: &str) -> Dir {
            let d = std::env::temp_dir().join(format!("rec-transcript-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            Dir(d)
        }
        fn video(&self, name: &str) -> PathBuf {
            let p = self.0.join(name);
            std::fs::write(&p, "v").unwrap();
            p
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn auto_transcript_uses_settings_model() {
        use crate::editor::subtitles::ModelChoice;
        let d = Dir::new("pick");
        let put = |m: ModelChoice| std::fs::File::create(d.0.join(m.file())).unwrap().set_len(m.bytes()).unwrap();
        put(ModelChoice::TinyEn);
        assert_eq!(pick_model(&d.0, ModelChoice::Small, "vi"), None, "no silent fallback to tiny.en");
        put(ModelChoice::Small);
        assert_eq!(pick_model(&d.0, ModelChoice::Small, "vi"), Some((d.0.join("ggml-small.bin"), "vi".to_string())));
        assert_eq!(pick_model(&d.0, ModelChoice::Small, "auto"), Some((d.0.join("ggml-small.bin"), "lock".to_string())));
        assert_eq!(pick_model(&d.0, ModelChoice::TinyEn, "vi"), Some((d.0.join("ggml-tiny.en.bin"), "en".to_string())));
        set_choice(ModelChoice::Small, "ja");
        assert_eq!(choice(), (ModelChoice::Small, "ja".to_string()));
    }

    fn setup(tag: &str) -> (Dir, Arc<Fake>, Transcriber) {
        let f = Arc::new(Fake::default());
        (Dir::new(tag), f.clone(), Transcriber::new(f))
    }

    fn until(mut done: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(5);
        while !done() {
            assert!(Instant::now() < end, "timed out");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Polls while idle until nothing is queued or running; returns every status line.
    fn drain(t: &mut Transcriber) -> Vec<String> {
        let mut all = Vec::new();
        until(|| {
            all.extend(t.poll(Busy::default()));
            t.queued() == 0 && !t.is_running()
        });
        all
    }

    #[test]
    fn nothing_starts_while_recording_exporting_or_an_agent_job_runs() {
        let (d, f, mut t) = setup("blocked");
        t.enqueue(d.video("a.mp4"));
        for busy in [Busy { recording: true, ..Busy::default() }, Busy { export: true, ..Busy::default() }, Busy { agent_job: true, ..Busy::default() }] {
            assert!(t.poll(busy).is_empty());
            assert_eq!((t.queued(), t.is_running(), f.started.load(SeqCst)), (1, false, 0), "{busy:?}");
        }
        assert_eq!(drain(&mut t), ["Transcript saved a.srt"]);
        assert_eq!(f.calls.lock().unwrap().as_slice(), ["a.mp4:auto:true"]);
    }

    #[test]
    fn a_new_recording_cancels_the_running_job_and_it_runs_again_afterwards() {
        let (d, f, mut t) = setup("requeue");
        f.hold.store(true, SeqCst);
        f.partial.store(true, SeqCst);
        t.enqueue(d.video("a.mp4"));
        t.poll(Busy::default());
        until(|| f.started.load(SeqCst) == 1);
        let rec = Busy { recording: true, ..Busy::default() };
        until(|| {
            t.poll(rec);
            !t.is_running()
        });
        assert_eq!(t.queued(), 1, "re-queued for after the recording");
        assert!(!d.0.join("a.srt").exists(), "partial transcript left behind");
        t.poll(rec);
        assert_eq!(f.started.load(SeqCst), 1, "must not restart during the recording");
        f.hold.store(false, SeqCst);
        f.partial.store(false, SeqCst);
        assert_eq!(drain(&mut t), ["Transcript saved a.srt"]);
        assert_eq!(f.started.load(SeqCst), 2);
    }

    #[test]
    fn queue_keeps_three_newest_one_per_recording() {
        let (d, f, mut t) = setup("cap");
        for n in ["a", "b", "c", "d", "c"] {
            t.enqueue(d.video(&format!("{n}.mp4")));
        }
        assert_eq!(t.queued(), 3, "oldest (a) dropped, duplicate c ignored");
        let all = drain(&mut t);
        assert_eq!(all, ["Transcript saved b.srt", "Transcript saved c.srt", "Transcript saved d.srt"]);
        assert_eq!(f.started.load(SeqCst), 3);
        assert!(!d.0.join("a.srt").exists());
    }

    #[test]
    fn short_and_silent_recordings_are_skipped_without_a_file() {
        let (d, f, mut t) = setup("skip");
        f.infos.lock().unwrap().insert("short.mp4".into(), info(1.9, true));
        f.infos.lock().unwrap().insert("mute.mp4".into(), info(30.0, false));
        f.infos.lock().unwrap().insert("edge.mp4".into(), info(2.0, true));
        for n in ["short", "mute", "edge"] {
            t.enqueue(d.video(&format!("{n}.mp4")));
        }
        assert_eq!(drain(&mut t), ["Transcript saved edge.srt"]);
        assert!(!d.0.join("short.srt").exists() && !d.0.join("mute.srt").exists());
        assert_eq!(f.started.load(SeqCst), 1);
    }

    #[test]
    fn a_missing_model_is_reported_once_per_run_and_never_downloaded() {
        let (d, f, mut t) = setup("nomodel");
        f.no_model.store(true, SeqCst);
        t.enqueue(d.video("a.mp4"));
        assert_eq!(t.poll(Busy::default()), [HINT_MODEL]);
        t.enqueue(d.video("b.mp4"));
        assert!(t.poll(Busy::default()).is_empty(), "the hint is shown once");
        assert_eq!((t.queued(), t.is_running(), f.started.load(SeqCst)), (0, false, 0));
        f.no_model.store(false, SeqCst);
        t.enqueue(d.video("c.mp4"));
        assert_eq!(drain(&mut t), ["Transcript saved c.srt"]);
    }

    #[test]
    fn an_existing_srt_is_never_overwritten() {
        let (d, _f, mut t) = setup("keep");
        std::fs::write(d.0.join("a.srt"), "mine").unwrap();
        t.enqueue(d.video("a.mp4"));
        assert_eq!(drain(&mut t), ["Transcript saved a_2.srt"]);
        assert_eq!(std::fs::read_to_string(d.0.join("a.srt")).unwrap(), "mine");
    }

    #[test]
    fn gpu_then_one_cpu_retry_then_a_fixed_failure_text_and_no_leftover() {
        let (d, f, mut t) = setup("retry");
        f.fail_gpu.store(true, SeqCst);
        t.enqueue(d.video("a.mp4"));
        assert_eq!(drain(&mut t), ["Transcript saved a.srt"]);
        assert_eq!(f.calls.lock().unwrap().as_slice(), ["a.mp4:auto:true", "a.mp4:auto:false"]);
        f.fail_all.store(true, SeqCst);
        f.partial.store(true, SeqCst);
        t.enqueue(d.video("b.mp4"));
        assert_eq!(drain(&mut t), [FAILED]);
        assert!(!d.0.join("b.srt").exists(), "a failed job left its partial file");
        assert_eq!(f.calls.lock().unwrap().len(), 4);
    }

    #[test]
    fn closing_cancels_deletes_only_its_own_partial_and_joins() {
        let (d, f, mut t) = setup("close");
        std::fs::write(d.0.join("a.srt"), "mine").unwrap();
        f.hold.store(true, SeqCst);
        f.partial.store(true, SeqCst);
        t.enqueue(d.video("a.mp4"));
        t.enqueue(d.video("b.mp4"));
        t.poll(Busy::default());
        until(|| f.started.load(SeqCst) == 1);
        t.cancel_all();
        assert!(t.join_bounded(Duration::from_secs(2)));
        assert_eq!((t.queued(), t.is_running()), (0, false));
        assert_eq!(std::fs::read_to_string(d.0.join("a.srt")).unwrap(), "mine");
        assert!(!d.0.join("a_2.srt").exists(), "its own partial file was kept");
        t.enqueue(d.video("c.mp4"));
        assert_eq!(t.queued(), 0, "nothing queues while closing");
        assert!(t.poll(Busy::default()).is_empty());
        assert_eq!(f.started.load(SeqCst), 1);
    }

    #[test]
    fn a_job_cancelled_by_closing_is_not_queued_again() {
        let (d, f, mut t) = setup("close-poll");
        f.hold.store(true, SeqCst);
        t.enqueue(d.video("a.mp4"));
        t.poll(Busy::default());
        until(|| f.started.load(SeqCst) == 1);
        t.cancel_all();
        until(|| {
            t.poll(Busy::default());
            !t.is_running()
        });
        assert_eq!((t.queued(), f.started.load(SeqCst)), (0, 1));
    }

    #[test]
    fn closing_wait_is_bounded_when_the_job_ignores_cancel() {
        let (d, f, mut t) = setup("stuck");
        f.hold.store(true, SeqCst);
        f.ignore_cancel.store(true, SeqCst);
        t.enqueue(d.video("a.mp4"));
        t.poll(Busy::default());
        until(|| f.started.load(SeqCst) == 1);
        t.cancel_all();
        let at = Instant::now();
        assert!(!t.join_bounded(Duration::from_millis(200)));
        assert!(at.elapsed() < Duration::from_secs(2));
        f.hold.store(false, SeqCst);
        assert!(t.join_bounded(Duration::from_secs(5)), "thread not joined");
    }

    /// Needs ffmpeg with the whisper filter and the downloaded tiny.en model; skips otherwise.
    #[test]
    #[ignore = "needs ffmpeg with whisper and the tiny.en model"]
    fn real_whisper_transcribes_a_generated_clip() {
        if Real.model().is_none() {
            eprintln!("skipped: tiny.en model not downloaded");
            return;
        }
        let d = Dir::new("e2e");
        let video = d.0.join("tone.mp4");
        let ok = crate::editor::cmd::command("ffmpeg")
            .args(["-v", "error", "-f", "lavfi", "-i", "sine=frequency=440:duration=3", "-f", "lavfi", "-i", "color=c=black:s=64x64:d=3", "-shortest", "-pix_fmt", "yuv420p"])
            .arg(&video)
            .status()
            .is_ok_and(|s| s.success());
        if !ok {
            eprintln!("skipped: ffmpeg could not make the clip");
            return;
        }
        let mut t = Transcriber::new(Arc::new(Real));
        t.enqueue(video);
        let lines = drain(&mut t);
        eprintln!("{lines:?}");
        assert!(lines.len() <= 1, "{lines:?}");
    }
}
