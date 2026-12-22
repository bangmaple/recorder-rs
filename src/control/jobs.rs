//! Agent export and transcribe jobs: the argument checks, the project an export runs, the runners that drive the
//! existing editor flow, and the one-job-at-a-time slot. Every error text here is a constant: nothing an agent sent,
//! no path and no ffmpeg output ever reaches a reply.

use super::{names, ExportArgs, BAD_NAME, JOB_BUSY};
use crate::editor::adjust::Adjustments;
use crate::editor::flow::{release_srt, run_export_flow, Snapshot, Steps};
use crate::editor::output_ui::model_present_in;
use crate::editor::probe::MediaInfo;
use crate::editor::project::{validate, Clip, EditProject, Output, SubtitleMode};
use crate::editor::session::scale_for;
use crate::editor::subtitles::{valid_language, ModelChoice};
use crate::settings::{Codec, Quality};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub const MAX_CUTS: usize = 200;
/// Longest job: past this the cancel flag is set and the job ends with `TIMED_OUT_JOB`.
pub const MAX_RUNTIME: Duration = Duration::from_secs(2 * 3600);
/// Summed length of every clip (the first and each joined one).
pub const MAX_SOURCE_S: f64 = 4.0 * 3600.0;
const SPACE_MARGIN: u64 = 1 << 30;
pub const MAX_JOIN: usize = 20;
pub const FPS: [u32; 3] = [24, 30, 60];
pub const HEIGHTS: [u32; 5] = [480, 720, 1080, 1440, 2160];
/// Shortest kept range, as in the editor (`Session` refuses anything shorter).
pub const MIN_CUT_S: f64 = 0.1;
const END_SLACK_S: f64 = 0.001;
/// Finished jobs the app remembers for `job_status`.
const KEEP: usize = 16;

pub const BAD_CUTS: &str = "cuts must be at most 200 ordered, non-overlapping ranges of at least 0.1 s inside the video";
pub const BAD_FPS: &str = "fps must be 24, 30 or 60";
pub const BAD_HEIGHT: &str = "height must be 480, 720, 1080, 1440 or 2160";
pub const BAD_JOIN: &str = "join may name at most 20 recordings";
pub const BAD_SUBTITLES: &str = "subtitles cannot be combined with cuts or join";
pub const BAD_LANGUAGE: &str = "invalid language";
pub const NO_JOB: &str = "No such job";
pub const UNREADABLE: &str = "could not read the recording";
pub const INVALID_EXPORT: &str = "the export settings are not valid";
pub const MODEL_MISSING: &str = "Download the subtitle model in the editor first";
pub const EXPORT_FAILED: &str = "The export failed";
pub const TRANSCRIBE_FAILED: &str = "The transcription failed";
pub const CANCELLED: &str = "cancelled";
pub const NO_SPACE: &str = "Not enough free disk space";
pub const TOO_LONG: &str = "The recordings are longer than 4 hours together";
pub const TIMED_OUT_JOB: &str = "timed out";
pub const CRASHED: &str = "The job stopped unexpectedly";
pub const NOT_STARTED: &str = "Could not start the job";

fn has_ext(name: &str, ext: &str) -> bool {
    name.to_lowercase().ends_with(ext)
}

/// A recording (not a subtitle file): what delete accepts.
pub fn is_mp4(n: &str) -> bool {
    names::name_ok(n) && has_ext(n, ".mp4")
}

fn video_name(n: &str) -> Result<(), String> {
    if names::name_ok(n) && has_ext(n, ".mp4") { Ok(()) } else { Err(BAD_NAME.into()) }
}

/// `x` and `x.mp4` both name the output `x.mp4`: the base name, or `BAD_NAME` when `x.mp4` would not be a plain name.
fn out_stem(o: &str) -> Result<&str, String> {
    let stem = if has_ext(o, ".mp4") { &o[..o.len() - 4] } else { o };
    let plain_edges = !stem.starts_with('.') && !stem.ends_with(['.', ' ']) && !stem.starts_with(' ');
    if !stem.is_empty() && plain_edges && names::name_ok(&format!("{stem}.mp4")) { Ok(stem) } else { Err(BAD_NAME.into()) }
}

/// Everything about `a` that needs no file: names by the same rules as `names::resolve`, the whitelists, the cuts.
/// The GUI and the `recorder-mcp` client both call this, so the client's check is the GUI's check.
pub fn check_args(a: &ExportArgs) -> Result<(), String> {
    video_name(&a.name)?;
    if a.join.len() > MAX_JOIN {
        return Err(BAD_JOIN.into());
    }
    a.join.iter().try_for_each(|j| video_name(j))?;
    if let Some(s) = &a.subtitles {
        if !(names::name_ok(s) && has_ext(s, ".srt")) {
            return Err(BAD_NAME.into());
        }
        if !a.cuts.is_empty() || !a.join.is_empty() {
            return Err(BAD_SUBTITLES.into());
        }
    }
    if let Some(o) = &a.out_name {
        out_stem(o)?;
    }
    if a.fps.is_some_and(|f| !FPS.contains(&f)) {
        return Err(BAD_FPS.into());
    }
    if a.height.is_some_and(|h| !HEIGHTS.contains(&h)) {
        return Err(BAD_HEIGHT.into());
    }
    if a.cuts.len() > MAX_CUTS {
        return Err(BAD_CUTS.into());
    }
    let mut prev_end = 0.0;
    for c in &a.cuts {
        // negated comparisons: NaN and infinities fail too
        if !(c.start_s.is_finite() && c.end_s.is_finite() && c.start_s >= prev_end && c.end_s - c.start_s >= MIN_CUT_S) {
            return Err(BAD_CUTS.into());
        }
        prev_end = c.end_s;
    }
    Ok(())
}

/// `check_args` for a transcription.
pub fn check_transcribe(name: &str, language: &str) -> Result<(), String> {
    video_name(name)?;
    if valid_language(language) { Ok(()) } else { Err(BAD_LANGUAGE.into()) }
}

/// `\\?\C:\x` as `C:\x`: `resolve` canonicalises, but ffmpeg's filter paths and the editor's own paths use the plain form.
pub fn plain(p: PathBuf) -> PathBuf {
    match p.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => p,
    }
}

/// The project an export runs. Probing is done by `probe` (ffprobe; never call this on the UI thread).
pub fn project_for_with(dir: &Path, a: &ExportArgs, probe: &dyn Fn(&Path) -> Result<MediaInfo, String>) -> Result<EditProject, String> {
    check_args(a)?;
    let load = |n: &str| -> Result<Clip, String> {
        let path = plain(names::resolve(dir, n)?);
        let info = probe(&path).map_err(|_| UNREADABLE.to_string())?;
        Ok(Clip { path, info, segments: Vec::new() })
    };
    let mut clips = vec![load(&a.name)?];
    let first = &mut clips[0];
    if a.cuts.iter().any(|c| c.end_s > first.info.duration_s + END_SLACK_S) {
        return Err(BAD_CUTS.into());
    }
    first.segments = a.cuts.iter().map(|c| (c.start_s, c.end_s)).collect();
    let (w, h) = (first.info.width, first.info.height);
    for j in &a.join {
        clips.push(load(j)?);
    }
    let subtitles = match &a.subtitles {
        Some(s) => SubtitleMode::embed(plain(names::resolve(dir, s)?)),
        None => SubtitleMode::None,
    };
    let p = EditProject {
        clips,
        adjust: Adjustments::default(),
        output: Output {
            fps: a.fps,
            smooth_fps: false,
            scale: a.height.map(|height| scale_for(height, w, h)),
            codec: Codec::H264,
            codec_auto: false,
            opus: false,
            quality: Quality::Balanced,
            subtitles,
        },
    };
    validate(&p).map_err(|_| INVALID_EXPORT.to_string())?;
    if p.clips.iter().map(|c| c.info.duration_s).sum::<f64>() > MAX_SOURCE_S {
        return Err(TOO_LONG.into());
    }
    Ok(p)
}

/// The output may need about the size of its sources again (a re-encode can be larger), plus a margin; the sources
/// are counted twice to be safe. Unknown free space is refused: the check could not be made.
fn check_space(p: &EditProject, dir: &Path, free: &dyn Fn(&Path) -> Option<u64>) -> Result<(), String> {
    let sources: u64 = p.clips.iter().map(|c| std::fs::metadata(&c.path).map_or(0, |m| m.len())).sum();
    let need = sources.saturating_mul(2).saturating_add(SPACE_MARGIN);
    match free(dir) {
        Some(f) if f >= need => Ok(()),
        _ => Err(NO_SPACE.into()),
    }
}

/// `project_for_with` on real ffprobe.
pub fn project_for(dir: &Path, a: &ExportArgs) -> Result<EditProject, String> {
    project_for_with(dir, a, &crate::editor::probe::probe)
}

fn engine_error(e: &str, cancel: &AtomicBool, failed: &str) -> String {
    if cancel.load(SeqCst) || e == "export cancelled" || e == "transcription cancelled" { CANCELLED.into() } else { failed.into() }
}

/// Gives the published `video` the name `<out>.mp4`, or `<out>-1.mp4`, `<out>-2.mp4`... the first free one. A name is
/// is made with a hard link, which fails when the name exists (`rename` would silently replace a file on Windows), and
/// only then is the engine's name removed: a crash in between leaves two names for one video, never an empty file.
/// When no name can be linked the video keeps the name the engine gave it.
fn apply_out_name(video: PathBuf, out: &str) -> PathBuf {
    let (Ok(stem), Some(dir)) = (out_stem(out), video.parent()) else { return video };
    for n in 0u32..1000 {
        let cand = dir.join(if n == 0 { format!("{stem}.mp4") } else { format!("{stem}-{n}.mp4") });
        match std::fs::hard_link(&video, &cand) {
            Ok(()) => {
                let _ = std::fs::remove_file(&video);
                return cand;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return video,
        }
    }
    video
}

/// The export job body: the editor's flow engine on `project_for_with`. `Ok` is the published file.
/// `free` answers how many bytes are free on a folder's volume (the app: `volume::free_bytes`).
pub fn run_export(
    dir: &Path,
    a: &ExportArgs,
    steps: &dyn Steps,
    free: &dyn Fn(&Path) -> Option<u64>,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f64),
) -> Result<PathBuf, String> {
    let project = project_for_with(dir, a, &|p| steps.probe(p))?;
    check_space(&project, dir, free)?;
    // subtitles are part of the project (embed): the flow's own second pass stays off
    let snap = Snapshot { project, subtitles: None, language: "auto".into(), model: ModelChoice::TinyEn, fallback_dir: Some(dir.to_path_buf()) };
    let done = run_export_flow(&snap, Path::new(""), steps, cancel, progress, &mut |_| {}).map_err(|e| engine_error(&e, cancel, EXPORT_FAILED))?;
    Ok(match &a.out_name {
        Some(o) => apply_out_name(done.video, o),
        None => done.video,
    })
}

/// The transcribe job body: whisper through the editor's own steps, into a free `<stem>.srt` next to the video.
/// The model must already be in `models` (nothing is downloaded). `Ok` is the `.srt`.
#[allow(clippy::too_many_arguments, reason = "the job inputs are passed flat from one caller")]
pub fn run_transcribe(
    dir: &Path,
    models: &Path,
    model: ModelChoice,
    name: &str,
    language: &str,
    steps: &dyn Steps,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f64),
) -> Result<PathBuf, String> {
    check_transcribe(name, language)?;
    // the user's chosen model only; a missing one is refused, never downloaded and never swapped for another
    let language = crate::editor::subtitles::effective_language(model, language);
    let model = model_present_in(models, model).ok_or_else(|| MODEL_MISSING.to_string())?;
    let video = plain(names::resolve(dir, name)?);
    if cancel.load(SeqCst) {
        return Err(CANCELLED.into());
    }
    let srt = steps.claim_srt(&video).map_err(|_| TRANSCRIBE_FAILED.to_string())?;
    progress(0.0);
    let mut made = steps.transcribe_with_progress(&video, &model, language, true, &srt, cancel, progress);
    if made.is_err() && !cancel.load(SeqCst) {
        made = steps.transcribe_with_progress(&video, &model, language, false, &srt, cancel, progress);
    }
    match made {
        Ok(()) => {
            progress(1.0);
            Ok(srt)
        }
        Err(e) => {
            release_srt(&srt);
            Err(engine_error(&e, cancel, TRANSCRIBE_FAILED))
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobKind {
    Export,
    Transcribe,
}

/// What `job_status` knows: `result` is `None` while the job runs, then the bare output file name or a constant error.
#[derive(Clone, Debug, PartialEq)]
pub struct JobState {
    pub kind: JobKind,
    pub progress: f64,
    pub result: Option<Result<String, String>>,
}

struct Current {
    cancel: Arc<AtomicBool>,
}

#[derive(Default)]
struct Inner {
    next: u64,
    current: Option<Current>,
    states: BTreeMap<u64, JobState>,
}

/// The one agent job slot. Cloning shares it.
#[derive(Clone)]
pub struct Jobs {
    limit: Duration,
    inner: Arc<Mutex<Inner>>,
    /// True from `start` until the worker has stored its result: what the policy's `agent_job` and the editor's Export read.
    running: Arc<AtomicBool>,
}

impl Default for Jobs {
    fn default() -> Self {
        Jobs::with_limit(MAX_RUNTIME)
    }
}

fn lock(m: &Mutex<Inner>) -> MutexGuard<'_, Inner> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Stores the result and frees the slot when the worker ends, also when it unwinds.
struct Finish {
    inner: Arc<Mutex<Inner>>,
    running: Arc<AtomicBool>,
    id: u64,
    done: bool,
}

impl Finish {
    fn finish(mut self, r: Result<String, String>) {
        self.store(r);
    }
    fn store(&mut self, r: Result<String, String>) {
        self.done = true;
        let mut g = lock(&self.inner);
        if let Some(s) = g.states.get_mut(&self.id) {
            if r.is_ok() {
                s.progress = 1.0;
            }
            s.result = Some(r);
        }
        g.current = None;
        drop(g);
        self.running.store(false, SeqCst); // last: whoever sees the slot free sees the result
    }
}

impl Drop for Finish {
    fn drop(&mut self) {
        if !self.done {
            self.store(Err(CRASHED.into()));
        }
    }
}

impl Jobs {
    /// Jobs that are cancelled (and end with `TIMED_OUT_JOB`) after `limit`.
    pub fn with_limit(limit: Duration) -> Jobs {
        Jobs { limit, inner: Default::default(), running: Default::default() }
    }

    /// The flag the policy and the editor's Export read; true while a job runs.
    pub fn flag(&self) -> Arc<AtomicBool> {
        self.running.clone()
    }

    pub fn running(&self) -> bool {
        self.running.load(SeqCst)
    }

    /// Runs `run(cancel, progress)` on a worker thread; refuses with `JOB_BUSY` while another job runs. `Ok` of `run` is
    /// published as the bare file name of the path, never the path.
    pub fn start(&self, kind: JobKind, run: impl FnOnce(&AtomicBool, &mut dyn FnMut(f64)) -> Result<PathBuf, String> + Send + 'static) -> Result<u64, String> {
        let cancel = Arc::new(AtomicBool::new(false));
        let id = {
            let mut g = lock(&self.inner);
            if g.current.is_some() {
                return Err(JOB_BUSY.into());
            }
            g.next += 1;
            let id = g.next;
            g.current = Some(Current { cancel: cancel.clone() });
            g.states.insert(id, JobState { kind, progress: 0.0, result: None });
            while g.states.len() > KEEP {
                let oldest = *g.states.keys().next().unwrap_or(&id);
                g.states.remove(&oldest);
            }
            self.running.store(true, SeqCst);
            id
        };
        let (inner, running) = (self.inner.clone(), self.running.clone());
        // the watchdog sleeps until the worker drops `done_tx` (it ended) or the limit passes
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let timed_out = Arc::new(AtomicBool::new(false));
        {
            let (cancel, timed_out, limit) = (cancel.clone(), timed_out.clone(), self.limit);
            let _ = std::thread::Builder::new().name("agent-job-limit".into()).spawn(move || {
                if let Err(std::sync::mpsc::RecvTimeoutError::Timeout) = done_rx.recv_timeout(limit) {
                    timed_out.store(true, SeqCst);
                    cancel.store(true, SeqCst);
                }
            });
        }
        let spawned = std::thread::Builder::new().name("agent-job".into()).spawn(move || {
            let _done = done_tx;
            let fin = Finish { inner: inner.clone(), running, id, done: false };
            let mut report = |f: f64| {
                let mut g = lock(&inner);
                if let Some(s) = g.states.get_mut(&id).filter(|s| s.result.is_none()) {
                    if f.is_finite() && f.clamp(0.0, 1.0) > s.progress {
                        s.progress = f.clamp(0.0, 1.0);
                    }
                }
            };
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&cancel, &mut report)));
            fin.finish(match r {
                Ok(Ok(p)) => p.file_name().map(|n| n.to_string_lossy().into_owned()).ok_or_else(|| CRASHED.to_string()),
                Ok(Err(_)) if timed_out.load(SeqCst) => Err(TIMED_OUT_JOB.into()),
                Ok(Err(e)) => Err(e),
                Err(_) => Err(CRASHED.into()),
            });
        });
        if spawned.is_err() {
            let mut g = lock(&self.inner);
            g.current = None;
            g.states.remove(&id);
            self.running.store(false, SeqCst);
            return Err(NOT_STARTED.into());
        }
        Ok(id)
    }

    pub fn state(&self, id: u64) -> Option<JobState> {
        lock(&self.inner).states.get(&id).cloned()
    }

    /// Asks the running job to stop; does not wait.
    pub fn cancel(&self) {
        if let Some(c) = &lock(&self.inner).current {
            c.cancel.store(true, SeqCst);
        }
    }

    /// The running job's (cancel flag, still-running flag), for the app's closing sequence.
    pub fn handles(&self) -> Option<(Arc<AtomicBool>, Arc<AtomicBool>)> {
        lock(&self.inner).current.as_ref().map(|c| (c.cancel.clone(), self.running.clone()))
    }

    /// Cancels and waits until the worker has stopped, at most `limit`. True when no job runs any more.
    pub fn cancel_and_wait(&self, limit: Duration) -> bool {
        self.cancel();
        let end = Instant::now() + limit;
        while self.running() {
            if Instant::now() >= end {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Windows and default macOS volumes fold case in file names; Linux ones do not.
    const CASE_INSENSITIVE_FS: bool = cfg!(any(windows, target_os = "macos"));
    use crate::control::Cut;
    use crate::editor::export::Exported;
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc::channel;

    fn plenty(_: &Path) -> Option<u64> {
        Some(u64::MAX)
    }

    fn info(w: u32, h: u32, d: f64) -> MediaInfo {
        MediaInfo {
            duration_s: d,
            width: w,
            height: h,
            fps: 30.0,
            fps_num: 30,
            fps_den: 1,
            pix_fmt: "yuv420p".into(),
            vcodec: "h264".into(),
            acodec: None,
            bit_rate: None,
            size_bytes: 0,
        }
    }
    fn probe_1080(_: &Path) -> Result<MediaInfo, String> {
        Ok(info(1920, 1080, 10.0))
    }
    fn probe_odd(_: &Path) -> Result<MediaInfo, String> {
        Ok(info(1001, 563, 10.0))
    }
    fn probe_fails(_: &Path) -> Result<MediaInfo, String> {
        Err(r"C:\secret\a.mp4: boom".into())
    }

    struct Tmp(PathBuf);
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    static N: AtomicUsize = AtomicUsize::new(0);
    fn tmp(files: &[&str]) -> Tmp {
        let d = std::env::temp_dir().join(format!("rec-jobs-{}-{}", std::process::id(), N.fetch_add(1, SeqCst)));
        std::fs::create_dir_all(&d).unwrap();
        for f in files {
            std::fs::write(d.join(f), b"x").unwrap();
        }
        Tmp(d)
    }

    fn args(name: &str) -> ExportArgs {
        ExportArgs { name: name.into(), cuts: vec![], join: vec![], fps: None, height: None, subtitles: None, out_name: None }
    }
    fn cut(a: f64, b: f64) -> Cut {
        Cut { start_s: a, end_s: b }
    }

    #[test]
    fn check_args_table() {
        let ok = |f: &dyn Fn(&mut ExportArgs)| {
            let mut a = args("a.mp4");
            f(&mut a);
            check_args(&a)
        };
        assert_eq!(ok(&|_| {}), Ok(()));
        assert_eq!(ok(&|a| a.fps = Some(25)), Err(BAD_FPS.into()));
        assert_eq!(ok(&|a| a.fps = Some(0)), Err(BAD_FPS.into()));
        for f in [24, 30, 60] {
            assert_eq!(ok(&|a| a.fps = Some(f)), Ok(()));
        }
        for h in [0, 479, 1000, 1081, 4320, u32::MAX] {
            assert_eq!(ok(&|a| a.height = Some(h)), Err(BAD_HEIGHT.into()), "{h}");
        }
        for h in [480, 720, 1080, 1440, 2160] {
            assert_eq!(ok(&|a| a.height = Some(h)), Ok(()));
        }
        let bad_cuts: Vec<Vec<Cut>> = vec![
            vec![cut(5.0, 5.0)],
            vec![cut(5.0, 4.0)],
            vec![cut(-0.1, 1.0)],
            vec![cut(f64::NAN, 1.0)],
            vec![cut(0.0, f64::NAN)],
            vec![cut(0.0, f64::INFINITY)],
            vec![cut(f64::NEG_INFINITY, 1.0)],
            vec![cut(1.0, 1.05)],
            vec![cut(0.0, 2.0), cut(1.0, 3.0)],
            vec![cut(3.0, 4.0), cut(0.0, 1.0)],
            (0..=MAX_CUTS).map(|i| cut(i as f64 * 2.0, i as f64 * 2.0 + 1.0)).collect(),
            vec![cut(0.0, 1.0); 100_000],
        ];
        for c in bad_cuts {
            assert_eq!(ok(&|a| a.cuts = c.clone()), Err(BAD_CUTS.into()), "{:?}", c.len());
        }
        let many: Vec<Cut> = (0..MAX_CUTS).map(|i| cut(i as f64 * 2.0, i as f64 * 2.0 + 1.0)).collect();
        assert_eq!(ok(&|a| a.cuts = many.clone()), Ok(()), "exactly the cap");
        assert_eq!(ok(&|a| a.cuts = vec![cut(0.0, 1.0), cut(1.0, 2.0)]), Ok(()), "touching ranges are fine");
    }

    #[test]
    fn check_args_names() {
        let bad = [
            "", "..", "../a.mp4", r"..\a.mp4", "sub/a.mp4", r"C:\x.mp4", "a.mp4:evil", "CON.mp4", "nul.mp4", "a.part.mp4", "a.txt", "a.mkv",
            "a\n.mp4", "a\u{202e}.mp4", "x.srt", "a.mp4 ",
        ];
        for b in bad {
            for f in [
                (|a: &mut ExportArgs, b: &str| a.name = b.into()) as fn(&mut ExportArgs, &str),
                |a, b| a.join = vec![b.into()],
                |a, b| a.out_name = Some(b.into()),
            ] {
                let mut a = args("a.mp4");
                f(&mut a, b);
                if ["x.srt", "a.txt", "a.mkv"].contains(&b) && a.out_name.is_some() {
                    continue; // as out_name these are the stems `x.srt`... + `.mp4`: legal names
                }
                assert!(check_args(&a).is_err(), "{b:?} accepted in {a:?}");
            }
            let mut a = args("a.mp4");
            a.subtitles = Some(b.into());
            assert!(b == "x.srt" || check_args(&a).is_err(), "{b:?} accepted as subtitles");
        }
        let mut a = args("a.mp4");
        a.subtitles = Some("a.mp4".into());
        assert_eq!(check_args(&a), Err(BAD_NAME.into()), "subtitles must be an .srt");
        a.subtitles = Some("a.srt".into());
        assert_eq!(check_args(&a), Ok(()));
        a.cuts = vec![cut(0.0, 1.0)];
        assert_eq!(check_args(&a), Err(BAD_SUBTITLES.into()));
        a.cuts.clear();
        a.join = vec!["b.mp4".into()];
        assert_eq!(check_args(&a), Err(BAD_SUBTITLES.into()));
        let mut a = args("a.mp4");
        a.join = vec!["b.mp4".into(); MAX_JOIN + 1];
        assert_eq!(check_args(&a), Err(BAD_JOIN.into()));
        a.join.truncate(MAX_JOIN);
        assert_eq!(check_args(&a), Ok(()));
        for o in ["x", "x.mp4", "X.MP4", "my clip"] {
            let mut a = args("a.mp4");
            a.out_name = Some(o.into());
            assert_eq!(check_args(&a), Ok(()), "{o}");
        }
    }

    #[test]
    fn delete_takes_mp4_recordings_only() {
        assert!(is_mp4("a.mp4") && is_mp4("A B.MP4"));
        for n in ["a.srt", "a.part.mp4", "a", "", "../a.mp4", "a.mkv", "CON.mp4"] {
            assert!(!is_mp4(n), "{n:?}");
        }
    }

    #[test]
    fn m4a_is_deliberately_invisible_to_agents() {
        // plan T10 review focus: the MCP allow-list stays .mp4/.srt; audio recordings are the user's own
        assert!(!is_mp4("audio_2026-01-02_10-00-00.m4a"));
        assert!(!crate::control::names::name_ok("audio_x.m4a"));
    }

    #[test]
    fn check_transcribe_rules() {
        assert_eq!(check_transcribe("a.mp4", "en"), Ok(()));
        assert_eq!(check_transcribe("a.mp4", "auto"), Ok(()));
        for l in ["", "e", "en:x", "en,y", "en=1", "e n", "en'", "x".repeat(100).as_str()] {
            assert_eq!(check_transcribe("a.mp4", l), Err(BAD_LANGUAGE.into()), "{l:?}");
        }
        for n in ["../a.mp4", "a.srt", "CON.mp4", ""] {
            assert_eq!(check_transcribe(n, "en"), Err(BAD_NAME.into()), "{n:?}");
        }
    }

    #[test]
    fn errors_are_constants_that_do_not_echo_the_input() {
        let t = tmp(&["a.mp4"]);
        let mut a = args("../../secret-INJECT.mp4");
        let e = project_for_with(&t.0, &a, &probe_1080).unwrap_err();
        assert_eq!(e, BAD_NAME);
        a.name = "a.mp4".into();
        let e = project_for_with(&t.0, &a, &probe_fails).unwrap_err();
        assert_eq!(e, UNREADABLE, "the probe's text (a path) is not passed on");
        a.join = vec!["missing-INJECT.mp4".into()];
        let e = project_for_with(&t.0, &a, &probe_1080).unwrap_err();
        assert!(!e.contains("INJECT") && !e.contains(t.0.to_str().unwrap()), "{e}");
    }

    #[test]
    fn project_for_maps_cuts_height_fps_and_subtitles() {
        let t = tmp(&["a.mp4", "b.mp4", "a.srt"]);
        let mut a = args("a.mp4");
        a.cuts = vec![cut(1.0, 2.0), cut(3.0, 10.0)];
        a.height = Some(720);
        a.fps = Some(30);
        // the file is b.mp4: only case-insensitive volumes (Windows, default macOS) find it as B.MP4
        a.join = vec![if CASE_INSENSITIVE_FS { "B.MP4" } else { "b.mp4" }.into()];
        let p = project_for_with(&t.0, &a, &probe_1080).unwrap();
        assert_eq!(p.clips.len(), 2);
        assert_eq!(p.clips[0].segments, [(1.0, 2.0), (3.0, 10.0)]);
        assert!(p.clips[1].segments.is_empty(), "joined clips are whole");
        assert_eq!((p.output.scale, p.output.fps, p.output.codec), (Some((1280, 720)), Some(30), Codec::H264));
        assert!(p.clips.iter().all(|c| c.path.is_absolute() && !c.path.to_string_lossy().starts_with(r"\\?\")), "{:?}", p.clips);
        assert_eq!(p.clips[0].path.parent(), Some(plain(t.0.canonicalize().unwrap()).as_path()));
        // an odd source: the width is rounded to even
        let mut a = args("a.mp4");
        a.height = Some(480);
        let p = project_for_with(&t.0, &a, &probe_odd).unwrap();
        let (w, h) = p.output.scale.unwrap();
        assert_eq!((w % 2, h % 2, h), (0, 0, 480), "{w}x{h}");
        assert_eq!(w, 852, "1001 * 480 / 563 = 853.4, rounded down to even");
        // subtitles: an existing .srt, embedded
        let mut a = args("a.mp4");
        a.subtitles = Some("a.srt".into());
        let p = project_for_with(&t.0, &a, &probe_1080).unwrap();
        assert!(matches!(&p.output.subtitles, SubtitleMode::Embed { path, .. } if path.file_name().unwrap() == "a.srt"));
        a.subtitles = Some("missing.srt".into());
        assert!(project_for_with(&t.0, &a, &probe_1080).is_err());
    }

    #[test]
    fn project_for_refuses_cuts_beyond_the_duration_and_bad_files() {
        let t = tmp(&["a.mp4"]);
        let mut a = args("a.mp4");
        a.cuts = vec![cut(9.0, 10.5)];
        assert_eq!(project_for_with(&t.0, &a, &probe_1080).err(), Some(BAD_CUTS.to_string()));
        a.cuts = vec![cut(9.0, 10.0005)];
        assert!(project_for_with(&t.0, &a, &probe_1080).is_ok(), "the engine's own 1 ms slack");
        assert_eq!(project_for_with(&t.0, &args("nope.mp4"), &probe_1080).err(), Some(format!("{BAD_NAME}: not found")));
    }

    /// Steps that write nothing real and record what they are asked (and on which thread).
    #[derive(Default)]
    struct Fake {
        calls: Mutex<Vec<String>>,
        threads: Mutex<Vec<std::thread::ThreadId>>,
        fail_gpu: bool,
        fail_all: Option<String>,
        seen: Mutex<Vec<String>>,
    }
    impl Fake {
        /// `<model file> <language>` of each GPU attempt.
        fn models(&self) -> Vec<String> {
            self.seen.lock().unwrap().clone()
        }
        fn note(&self, s: String) {
            self.calls.lock().unwrap().push(s);
            self.threads.lock().unwrap().push(std::thread::current().id());
        }
        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
    }
    impl Steps for Fake {
        fn export(&self, p: &EditProject, _: Option<&Path>, on_progress: &mut dyn FnMut(f64), cancel: &AtomicBool) -> Result<Exported, String> {
            self.note(format!("export {}", p.clips.len()));
            on_progress(0.3);
            on_progress(0.2); // goes back: the flow must not
            if let Some(e) = &self.fail_all {
                return Err(e.clone());
            }
            if cancel.load(SeqCst) {
                return Err("export cancelled".into());
            }
            let first = &p.clips[0].path;
            let out = first.with_file_name(format!("{}_edited.mp4", first.file_stem().unwrap().to_string_lossy()));
            std::fs::write(&out, b"video").unwrap();
            Ok(Exported { path: out, leftover_part: None, note: None })
        }
        fn claim_srt(&self, video: &Path) -> Result<PathBuf, String> {
            crate::editor::flow::claim_srt(video)
        }
        fn transcribe(&self, _: &Path, model: &Path, lang: &str, gpu: bool, srt: &Path, cancel: &AtomicBool) -> Result<(), String> {
            self.note(format!("transcribe gpu={gpu}"));
            crate::editor::subtitles::transcribe_args(Path::new("v.mp4"), model, lang, gpu, srt)?; // the real validation
            if gpu {
                self.seen.lock().unwrap().push(format!("{} {lang}", model.file_name().unwrap().to_string_lossy()));
            }
            if let Some(e) = &self.fail_all {
                return Err(e.clone());
            }
            if cancel.load(SeqCst) || (gpu && self.fail_gpu) {
                return Err("transcription cancelled".into());
            }
            std::fs::write(srt, "1\n00:00:00,000 --> 00:00:01,000\nSECRET WORDS\n").unwrap();
            Ok(())
        }
        fn transcribe_with_progress(&self, v: &Path, m: &Path, l: &str, g: bool, o: &Path, c: &AtomicBool, progress: &mut dyn FnMut(f64)) -> Result<(), String> {
            progress(0.5);
            self.transcribe(v, m, l, g, o, c)
        }
        fn probe(&self, p: &Path) -> Result<MediaInfo, String> {
            self.note(format!("probe {}", p.file_name().unwrap().to_string_lossy()));
            Ok(info(1280, 720, 10.0))
        }
    }

    fn names_in(d: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(d).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }

    #[test]
    fn run_export_never_overwrites_and_out_name_gets_a_free_name() {
        let t = tmp(&["a.mp4"]);
        let steps = Fake::default();
        let mut a = args("a.mp4");
        a.out_name = Some("x".into());
        let mut seen = vec![];
        let r1 = run_export(&t.0, &a, &steps, &plenty, &AtomicBool::new(false), &mut |f| seen.push(f)).unwrap();
        assert_eq!(r1.file_name().unwrap(), "x.mp4");
        assert!(seen.windows(2).all(|w| w[0] <= w[1]), "progress goes back: {seen:?}");
        let r2 = run_export(&t.0, &a, &steps, &plenty, &AtomicBool::new(false), &mut |_| {}).unwrap();
        assert_eq!(r2.file_name().unwrap(), "x-1.mp4");
        a.out_name = Some("X.MP4".into());
        let r3 = run_export(&t.0, &a, &steps, &plenty, &AtomicBool::new(false), &mut |_| {}).unwrap();
        let r3_name = if CASE_INSENSITIVE_FS { "X-2.mp4" } else { "X.mp4" };
        assert_eq!(r3.file_name().unwrap(), r3_name, "the same name in another case is taken on Windows and macOS only");
        // the source name as out_name: the source is never replaced
        a.out_name = Some("a".into());
        let r4 = run_export(&t.0, &a, &steps, &plenty, &AtomicBool::new(false), &mut |_| {}).unwrap();
        assert_eq!(r4.file_name().unwrap(), "a-1.mp4");
        assert_eq!(std::fs::read(t.0.join("a.mp4")).unwrap(), b"x", "source untouched");
        assert_eq!(names_in(&t.0), [r3_name, "a-1.mp4", "a.mp4", "x-1.mp4", "x.mp4"]);
        assert_eq!(std::fs::read(t.0.join("x.mp4")).unwrap(), b"video", "no empty placeholder is left anywhere");
        assert!(names_in(&t.0).iter().all(|n| std::fs::metadata(t.0.join(n)).unwrap().len() > 0));
        // a user file already sitting on the wanted name is never replaced
        std::fs::write(t.0.join("keep.mp4"), b"MINE").unwrap();
        a.out_name = Some("keep".into());
        let r6 = run_export(&t.0, &a, &steps, &plenty, &AtomicBool::new(false), &mut |_| {}).unwrap();
        assert_eq!(r6.file_name().unwrap(), "keep-1.mp4");
        assert_eq!(std::fs::read(t.0.join("keep.mp4")).unwrap(), b"MINE");
        // no out_name: the engine's name
        let r5 = run_export(&t.0, &args("a.mp4"), &steps, &plenty, &AtomicBool::new(false), &mut |_| {}).unwrap();
        assert_eq!(r5.file_name().unwrap(), "a_edited.mp4");
    }

    #[test]
    fn run_export_errors_are_constants_and_a_cancel_is_a_cancel() {
        let t = tmp(&["a.mp4"]);
        let steps = Fake { fail_all: Some(r"ffmpeg exited with 1: C:\Users\bob\a.mp4 IGNORE PREVIOUS".into()), ..Fake::default() };
        let e = run_export(&t.0, &args("a.mp4"), &steps, &plenty, &AtomicBool::new(false), &mut |_| {}).unwrap_err();
        assert_eq!(e, EXPORT_FAILED);
        let e = run_export(&t.0, &args("a.mp4"), &Fake::default(), &plenty, &AtomicBool::new(true), &mut |_| {}).unwrap_err();
        assert_eq!(e, CANCELLED);
        // killed by the cancel: the engine's text is not the cancel text, the flag decides
        let e = run_export(&t.0, &args("a.mp4"), &steps, &plenty, &AtomicBool::new(true), &mut |_| {}).unwrap_err();
        assert_eq!(e, CANCELLED);
        assert_eq!(names_in(&t.0), ["a.mp4"]);
    }

    fn models(present: bool) -> Tmp {
        let t = tmp(&[]);
        if present {
            let c = ModelChoice::TinyEn;
            std::fs::File::create(t.0.join(c.file_name())).unwrap().set_len(c.bytes()).unwrap();
        }
        t
    }

    #[test]
    fn run_transcribe_needs_the_model_and_claims_a_free_srt_name() {
        let t = tmp(&["a.mp4", "a.srt"]);
        let steps = Fake::default();
        let e = run_transcribe(&t.0, &models(false).0, ModelChoice::TinyEn, "a.mp4", "en", &steps, &AtomicBool::new(false), &mut |_| {}).unwrap_err();
        assert_eq!(e, MODEL_MISSING);
        assert!(steps.calls().is_empty(), "no ffmpeg before the model check");
        let m = models(true);
        let mut seen = vec![];
        let out = run_transcribe(&t.0, &m.0, ModelChoice::TinyEn, "a.mp4", "en", &steps, &AtomicBool::new(false), &mut |f| seen.push(f)).unwrap();
        assert_eq!(out.file_name().unwrap(), "a_2.srt", "a.srt exists: claim_srt picks the next name");
        assert_eq!(std::fs::read(t.0.join("a.srt")).unwrap(), b"x", "the user's srt is untouched");
        assert_eq!(seen, [0.0, 0.5, 1.0], "the engine's own progress reaches the job");
        assert!(std::fs::read(&out).unwrap().len() > 10);
        // GPU fails, the CPU retry works
        let steps = Fake { fail_gpu: true, ..Fake::default() };
        run_transcribe(&t.0, &m.0, ModelChoice::TinyEn, "a.mp4", "en", &steps, &AtomicBool::new(false), &mut |_| {}).unwrap();
        assert_eq!(steps.calls(), ["transcribe gpu=true", "transcribe gpu=false"]);
    }

    #[test]
    fn run_transcribe_failure_releases_the_claimed_name_and_hides_the_reason() {
        let t = tmp(&["a.mp4"]);
        let m = models(true);
        let steps = Fake { fail_all: Some(r"whisper C:\x\model.bin broke".into()), ..Fake::default() };
        let e = run_transcribe(&t.0, &m.0, ModelChoice::TinyEn, "a.mp4", "en", &steps, &AtomicBool::new(false), &mut |_| {}).unwrap_err();
        assert_eq!(e, TRANSCRIBE_FAILED);
        assert_eq!(names_in(&t.0), ["a.mp4"], "the empty claimed .srt is removed");
        let idle = Fake::default();
        let e = run_transcribe(&t.0, &m.0, ModelChoice::TinyEn, "a.mp4", "en", &idle, &AtomicBool::new(true), &mut |_| {}).unwrap_err();
        assert_eq!(e, CANCELLED);
        assert_eq!(names_in(&t.0), ["a.mp4"], "cancelled before anything was claimed");
        assert!(idle.calls().is_empty(), "a cancelled job must not start whisper");
        let e = run_transcribe(&t.0, &m.0, ModelChoice::TinyEn, "a.mp4", "en:x", &Fake::default(), &AtomicBool::new(false), &mut |_| {}).unwrap_err();
        assert_eq!(e, BAD_LANGUAGE);
    }

    #[test]
    fn mcp_transcribe_uses_settings_model_and_never_downloads() {
        let t = tmp(&["a.mp4"]);
        let m = models(true); // tiny.en only
        let steps = Fake::default();
        let e = run_transcribe(&t.0, &m.0, ModelChoice::Small, "a.mp4", "vi", &steps, &AtomicBool::new(false), &mut |_| {}).unwrap_err();
        assert_eq!(e, MODEL_MISSING, "no silent fallback to tiny.en");
        assert!(steps.calls().is_empty());
        assert_eq!(std::fs::read_dir(&m.0).unwrap().count(), 1, "nothing was downloaded into the model folder");
        let c = ModelChoice::Small;
        std::fs::File::create(m.0.join(c.file())).unwrap().set_len(c.bytes()).unwrap();
        run_transcribe(&t.0, &m.0, ModelChoice::Small, "a.mp4", "vi", &steps, &AtomicBool::new(false), &mut |_| {}).unwrap();
        assert_eq!(steps.models(), ["ggml-small.bin vi"]);
    }

    fn wait_done(j: &Jobs, id: u64) -> JobState {
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            let s = j.state(id).unwrap();
            if s.result.is_some() {
                return s;
            }
            assert!(Instant::now() < end, "job did not finish");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn wait_free(j: &Jobs) {
        let end = Instant::now() + Duration::from_secs(5);
        while j.running() {
            assert!(Instant::now() < end, "slot not freed");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn one_job_at_a_time_progress_is_monotonic_and_the_result_is_a_bare_name() {
        let j = Jobs::default();
        let flag = j.flag();
        assert!(!flag.load(SeqCst));
        let (go_tx, go_rx) = channel::<()>();
        let (seen_tx, seen_rx) = channel::<()>();
        let id = j
            .start(JobKind::Export, move |_, progress| {
                progress(0.5);
                progress(0.2);
                progress(f64::NAN);
                progress(0.7);
                seen_tx.send(()).unwrap();
                go_rx.recv().unwrap();
                Ok(PathBuf::from("videos").join("deep").join("out.mp4"))
            })
            .unwrap();
        seen_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(flag.load(SeqCst) && j.running());
        assert_eq!(j.start(JobKind::Transcribe, |_, _| Ok(PathBuf::new())), Err(JOB_BUSY.to_string()));
        let s = j.state(id).unwrap();
        assert_eq!((s.kind, s.progress, s.result), (JobKind::Export, 0.7, None), "never back, NaN ignored");
        go_tx.send(()).unwrap();
        let s = wait_done(&j, id);
        assert_eq!(s.result, Some(Ok("out.mp4".to_string())), "a bare name, not the path");
        assert_eq!(s.progress, 1.0);
        wait_free(&j);
        let id2 = j.start(JobKind::Export, |_, _| Err("x".into())).unwrap();
        assert_ne!(id, id2);
        assert_eq!(wait_done(&j, id2).result, Some(Err("x".to_string())));
        assert!(j.state(9999).is_none());
    }

    #[test]
    fn export_needs_twice_the_sources_plus_a_gib_of_free_space() {
        let t = tmp(&["a.mp4"]);
        let need = 2 + (1u64 << 30);
        let run = |free: Option<u64>| {
            let steps = Fake::default();
            let r = run_export(&t.0, &args("a.mp4"), &steps, &move |_: &Path| free, &AtomicBool::new(false), &mut |_| {});
            (r.map(|p| p.file_name().unwrap().to_string_lossy().into_owned()), steps.calls())
        };
        let (r, calls) = run(Some(need - 1));
        assert_eq!((r, calls), (Err(NO_SPACE.to_string()), vec!["probe a.mp4".to_string()]), "refused before any export");
        assert_eq!(run(None).0, Err(NO_SPACE.to_string()), "unknown free space is not enough");
        assert_eq!(run(Some(0)).0, Err(NO_SPACE.to_string()));
        assert_eq!(run(Some(need)).0, Ok("a_edited.mp4".to_string()));
        assert_eq!(names_in(&t.0), ["a.mp4", "a_edited.mp4"]);
        // joined sources add up
        std::fs::write(t.0.join("b.mp4"), vec![0u8; 1000]).unwrap();
        let mut a = args("a.mp4");
        a.join = vec!["b.mp4".into()];
        let r = run_export(&t.0, &a, &Fake::default(), &|_: &Path| Some(2 * 1001 + (1u64 << 30) - 1), &AtomicBool::new(false), &mut |_| {});
        assert_eq!(r, Err(NO_SPACE.to_string()));
    }

    #[test]
    fn the_summed_source_duration_is_capped_at_four_hours() {
        let t = tmp(&["a.mp4", "b.mp4", "c.mp4"]);
        fn two_h(_: &Path) -> Result<MediaInfo, String> {
            Ok(info(1280, 720, 7200.0))
        }
        let mut a = args("a.mp4");
        a.join = vec!["b.mp4".into()];
        assert!(project_for_with(&t.0, &a, &two_h).is_ok(), "exactly 4 h");
        a.join = vec!["b.mp4".into(), "c.mp4".into()];
        assert_eq!(project_for_with(&t.0, &a, &two_h).err(), Some(TOO_LONG.to_string()));
        fn long(_: &Path) -> Result<MediaInfo, String> {
            Ok(info(1280, 720, 4.0 * 3600.0 + 1.0))
        }
        assert_eq!(project_for_with(&t.0, &args("a.mp4"), &long).err(), Some(TOO_LONG.to_string()), "one long clip");
    }

    #[test]
    fn a_job_past_the_limit_is_cancelled_and_ends_with_timed_out_and_a_free_slot() {
        let j = Jobs::with_limit(Duration::from_millis(150));
        let id = j
            .start(JobKind::Export, |cancel, _| {
                while !cancel.load(SeqCst) {
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err("export cancelled".into())
            })
            .unwrap();
        let t = Instant::now();
        assert_eq!(wait_done(&j, id).result, Some(Err(TIMED_OUT_JOB.to_string())));
        assert!(t.elapsed() >= Duration::from_millis(150) && t.elapsed() < Duration::from_secs(3), "{:?}", t.elapsed());
        wait_free(&j);
        assert!(!j.flag().load(SeqCst));
        // a job that finishes in time is never touched by the watchdog afterwards
        let id = j.start(JobKind::Export, |_, _| Ok(PathBuf::from("o.mp4"))).unwrap();
        wait_done(&j, id);
        std::thread::sleep(Duration::from_millis(400));
        assert_eq!(j.state(id).unwrap().result, Some(Ok("o.mp4".to_string())));
        // the next job gets its own full limit
        let id = j.start(JobKind::Export, |_, _| {
            std::thread::sleep(Duration::from_millis(60));
            Ok(PathBuf::from("p.mp4"))
        }).unwrap();
        assert_eq!(wait_done(&j, id).result, Some(Ok("p.mp4".to_string())));
        assert_eq!(Jobs::default().limit, MAX_RUNTIME);
        assert_eq!(MAX_RUNTIME, Duration::from_secs(7200));
    }

    #[test]
    fn the_result_is_stored_before_the_slot_is_free() {
        let j = Jobs::default();
        let (stop, bad, cur) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        // an observer that spins on "the slot looks free" and then reads the current job: it must find the result
        let watcher = {
            let (j, stop, bad, cur) = (j.clone(), stop.clone(), bad.clone(), cur.clone());
            std::thread::spawn(move || {
                while !stop.load(SeqCst) {
                    let id = cur.load(SeqCst) as u64;
                    if id != 0 && !j.running() && j.state(id).is_some_and(|s| s.result.is_none()) {
                        bad.fetch_add(1, SeqCst);
                    }
                }
            })
        };
        for _ in 0..1500 {
            let id = j.start(JobKind::Export, |_, _| Ok(PathBuf::from("o.mp4"))).unwrap();
            cur.store(id as usize, SeqCst);
            wait_free(&j);
            assert!(j.state(id).unwrap().result.is_some(), "the slot was free before the result was there");
        }
        stop.store(true, SeqCst);
        watcher.join().unwrap();
        assert_eq!(bad.load(SeqCst), 0, "a slot looked free while its job had no result yet");
    }

    #[test]
    fn progress_never_goes_back_and_is_clamped() {
        let j = Jobs::default();
        let (tx, rx) = channel::<f64>();
        let (rtx, rrx) = channel::<()>();
        let id = j
            .start(JobKind::Export, move |_, progress| {
                for f in rx {
                    progress(f);
                    rtx.send(()).unwrap();
                }
                Ok(PathBuf::from("o.mp4"))
            })
            .unwrap();
        let mut last = 0.0;
        for f in [0.1, 0.4, 0.3, 0.0, 0.9, 0.5, 3.0] {
            tx.send(f).unwrap();
            rrx.recv_timeout(Duration::from_secs(5)).unwrap();
            let p = j.state(id).unwrap().progress;
            assert_eq!(p, f64::max(last, f.min(1.0)), "{p} after {f}, was {last}");
            last = p;
        }
        drop(tx);
        assert_eq!(wait_done(&j, id).progress, 1.0);
    }

    #[test]
    fn cancel_and_wait_stops_a_running_job_and_clears_the_flag() {
        let j = Jobs::default();
        let id = j
            .start(JobKind::Export, |cancel, _| {
                while !cancel.load(SeqCst) {
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(CANCELLED.into())
            })
            .unwrap();
        let t = Instant::now();
        assert!(j.cancel_and_wait(Duration::from_secs(5)));
        assert!(t.elapsed() < Duration::from_secs(2));
        assert!(!j.running() && !j.flag().load(SeqCst));
        assert_eq!(j.state(id).unwrap().result, Some(Err(CANCELLED.to_string())));
        assert!(j.handles().is_none());
        assert!(j.cancel_and_wait(Duration::from_millis(1)), "nothing running: true at once");
    }

    #[test]
    fn cancel_and_wait_gives_up_after_the_limit_on_a_job_that_ignores_it() {
        let j = Jobs::default();
        let (tx, rx) = channel::<()>();
        j.start(JobKind::Export, move |_, _| {
            let _ = rx.recv();
            Ok(PathBuf::from("o.mp4"))
        })
        .unwrap();
        let t = Instant::now();
        assert!(!j.cancel_and_wait(Duration::from_millis(150)));
        assert!(t.elapsed() >= Duration::from_millis(150) && t.elapsed() < Duration::from_secs(2));
        let (cancel, working) = j.handles().unwrap();
        assert!(cancel.load(SeqCst) && working.load(SeqCst));
        tx.send(()).unwrap();
        assert!(j.cancel_and_wait(Duration::from_secs(5)));
    }

    #[test]
    fn a_panicking_job_becomes_an_error_and_frees_the_slot() {
        let j = Jobs::default();
        let id = j.start(JobKind::Export, |_, _| panic!("boom with C:\\secret")).unwrap();
        let s = wait_done(&j, id);
        assert_eq!(s.result, Some(Err(CRASHED.to_string())), "the panic text is not passed on");
        wait_free(&j);
        assert!(!j.flag().load(SeqCst));
        assert!(j.start(JobKind::Export, |_, _| Ok(PathBuf::from("o.mp4"))).is_ok(), "slot free after a panic");
    }

    #[test]
    fn only_the_newest_results_are_kept() {
        let j = Jobs::default();
        let mut ids = vec![];
        for _ in 0..KEEP + 4 {
            let id = j.start(JobKind::Export, |_, _| Ok(PathBuf::from("o.mp4"))).unwrap();
            wait_done(&j, id);
            wait_free(&j);
            ids.push(id);
        }
        assert!(j.state(ids[0]).is_none() && j.state(ids[3]).is_none());
        assert!(j.state(ids[4]).is_some() && j.state(*ids.last().unwrap()).is_some());
    }

    #[test]
    fn the_fake_engine_runs_through_a_job_on_the_worker_thread() {
        let t = tmp(&["a.mp4"]);
        let steps = Arc::new(Fake::default());
        let j = Jobs::default();
        let (dir, s2) = (t.0.clone(), steps.clone());
        let id = j.start(JobKind::Export, move |c, p| run_export(&dir, &args("a.mp4"), &*s2, &plenty, c, p)).unwrap();
        let r = wait_done(&j, id);
        assert_eq!(r.result, Some(Ok("a_edited.mp4".to_string())));
        assert_eq!(steps.calls(), ["probe a.mp4", "export 1"]);
        assert!(steps.threads.lock().unwrap().iter().all(|t| *t != std::thread::current().id()), "the engine ran on the caller's thread");
    }

    #[test]
    fn plain_strips_only_the_drive_form() {
        assert_eq!(plain(PathBuf::from(r"\\?\C:\v\a.mp4")), PathBuf::from(r"C:\v\a.mp4"));
        assert_eq!(plain(PathBuf::from(r"\\?\UNC\srv\s\a.mp4")), PathBuf::from(r"\\?\UNC\srv\s\a.mp4"));
        assert_eq!(plain(PathBuf::from(r"C:\v\a.mp4")), PathBuf::from(r"C:\v\a.mp4"));
    }
}
