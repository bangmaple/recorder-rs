//! Transcription inside the app with whisper.cpp (feature `whisper`): ffmpeg decodes the audio, whisper runs on a
//! background-priority thread, and the caller's thread forwards cancel and progress.
//!
//! Cancel does not wait for that thread. whisper.cpp runs its graphs through a scheduler that never gets the abort
//! callback, so an encoder pass (over 10 s for large-v3-turbo on a CPU) finishes first; the thread then stops by itself.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use super::cmd::export_command;
use super::subtitles;

const POLL: Duration = Duration::from_millis(50);
const CANCELLED: &str = "transcription cancelled";
/// One engine at a time: a cancelled one still holds its model and cores until its current pass ends.
static ENGINE: Mutex<()> = Mutex::new(());

/// One subtitle cue; times are in centiseconds, as whisper.cpp counts them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Segment {
    pub start_cs: i64,
    pub end_cs: i64,
    pub text: String,
}

/// What the engine and the waiting thread share while it runs.
#[derive(Default)]
pub struct Control {
    stop: AtomicBool,
    pause: AtomicBool,
    percent: AtomicI32,
}

impl Control {
    /// The engine's abort check. It does not return while a recording is in progress, so the work stands still.
    pub fn should_abort(&self) -> bool {
        while self.pause.load(Ordering::SeqCst) && !self.stop.load(Ordering::SeqCst) {
            std::thread::sleep(POLL);
        }
        self.stop.load(Ordering::SeqCst)
    }
    pub fn set_percent(&self, p: i32) {
        self.percent.store(p, Ordering::SeqCst);
    }
}

pub struct Request<'a> {
    pub model: &'a Path,
    pub pcm: &'a [f32],
    /// `None`: detect once from the audio.
    pub language: Option<&'a str>,
    pub use_gpu: bool,
}

/// Writes `src`'s audio to the given file as 16 kHz mono f32le.
pub type Decode<'a> = dyn Fn(&Path, &Path, &AtomicBool) -> Result<(), String> + 'a;

pub struct Job<'a> {
    pub src: &'a Path,
    pub model: &'a Path,
    pub language: &'a str,
    pub use_gpu: bool,
    pub out_srt: &'a Path,
}

/// The whisper language for the app's value: `auto`/`lock` detect, a tag like `pt-BR` gives `pt`.
pub fn whisper_language(l: &str) -> Option<&str> {
    match l {
        "auto" | "lock" => None,
        tag => tag.split('-').next(),
    }
}

pub fn srt(segments: &[Segment]) -> String {
    let time = |cs: i64| {
        let cs = cs.max(0);
        format!("{:02}:{:02}:{:02},{:03}", cs / 360_000, cs / 6000 % 60, cs / 100 % 60, cs % 100 * 10)
    };
    let cues = segments.iter().filter_map(|s| {
        // one line per cue, and nothing that reads as a timing arrow
        let text = s.text.split_whitespace().collect::<Vec<_>>().join(" ").replace("-->", "->");
        (!text.is_empty()).then_some((s, text))
    });
    cues.enumerate().map(|(n, (s, text))| format!("{}\n{} --> {}\n{text}\n\n", n + 1, time(s.start_cs), time(s.end_cs))).collect()
}

pub fn decode_args(src: &Path, pcm: &Path) -> Vec<std::ffi::OsString> {
    let mut a: Vec<std::ffi::OsString> = ["-hide_banner", "-nostdin", "-y", "-i"].map(Into::into).into();
    a.push(src.into());
    a.extend(["-vn", "-ac", "1", "-ar", "16000", "-f", "f32le"].map(Into::into));
    a.push(pcm.into());
    a
}

/// Removes the file when dropped.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn samples(pcm: &Path) -> Result<Vec<f32>, String> {
    let bytes = std::fs::read(pcm).map_err(|e| format!("cannot read the decoded audio: {e}"))?;
    Ok(bytes.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect())
}

/// Blocks until the SRT is written. `paused` is read while it runs; cancel and failure leave no `out_srt`.
/// Cancel returns at once, even while `engine` is still inside a pass.
pub fn run<E>(job: &Job, cancel: &AtomicBool, paused: &AtomicBool, progress: &mut dyn FnMut(f64), decode: &Decode, engine: E) -> Result<(), String>
where
    E: FnOnce(&Request, &Arc<Control>) -> Result<Vec<Segment>, String> + Send + 'static,
{
    subtitles::remove_stale(job.out_srt)?;
    let cancelled = || cancel.load(Ordering::SeqCst);
    while paused.load(Ordering::SeqCst) && !cancelled() {
        std::thread::sleep(POLL);
    }
    if cancelled() {
        return Err(CANCELLED.into());
    }
    let pcm = {
        let scratch = Scratch(job.out_srt.with_extension("pcm.tmp"));
        decode(job.src, &scratch.0, cancel)?;
        samples(&scratch.0)?
    };
    let (model, use_gpu) = (job.model.to_path_buf(), job.use_gpu);
    let language = whisper_language(job.language).map(str::to_owned);
    let control = Arc::new(Control::default());
    let theirs = control.clone();
    let worker = std::thread::Builder::new().name("whisper".into()).spawn(move || {
        // on Linux the engine's own threads inherit this
        crate::platform::thread::background_priority();
        let _one = ENGINE.lock().unwrap_or_else(PoisonError::into_inner);
        if theirs.stop.load(Ordering::SeqCst) {
            return Err(CANCELLED.into());
        }
        engine(&Request { model: &model, pcm: &pcm, language: language.as_deref(), use_gpu }, &theirs)
    });
    let worker = worker.map_err(|e| format!("cannot start the whisper thread: {e}"))?;
    let mut shown = 0;
    while !worker.is_finished() {
        if cancelled() {
            // left to finish on its own: it owns its input and writes nothing
            control.stop.store(true, Ordering::SeqCst);
            return Err(CANCELLED.into());
        }
        control.pause.store(paused.load(Ordering::SeqCst), Ordering::SeqCst);
        let percent = control.percent.load(Ordering::SeqCst).clamp(0, 100);
        if percent > shown {
            shown = percent;
            progress(f64::from(percent) / 100.0);
        }
        std::thread::sleep(POLL);
    }
    let made = worker.join().unwrap_or_else(|_| Err("whisper crashed".into()));
    if cancelled() {
        return Err(CANCELLED.into());
    }
    let text = srt(&made?);
    if text.is_empty() {
        return Err("whisper produced no subtitles".into());
    }
    std::fs::write(job.out_srt, text).map_err(|e| {
        let _ = std::fs::remove_file(job.out_srt);
        format!("cannot write the subtitles: {e}")
    })?;
    progress(1.0);
    Ok(())
}

/// The real decoder: ffmpeg, killed on cancel.
pub fn ffmpeg_decode(src: &Path, pcm: &Path, cancel: &AtomicBool) -> Result<(), String> {
    let mut cmd = export_command("ffmpeg");
    cmd.args(decode_args(src, pcm));
    match subtitles::run_polled(cmd, "ffmpeg", cancel)? {
        subtitles::Outcome::Cancelled => Err(CANCELLED.into()),
        subtitles::Outcome::Finished(status, err) if !status.success() => Err(format!("ffmpeg exited with {status}: {}", subtitles::tail(&err))),
        subtitles::Outcome::Finished(..) => Ok(()),
    }
}

/// The real engine: whisper.cpp in this process, on half the cores (at most 8).
pub fn whisper_cpp(r: &Request, control: &Arc<Control>) -> Result<Vec<Segment>, String> {
    use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};
    whisper_rs::install_logging_hooks(); // without a log backend this silences whisper.cpp's stderr chatter
    let fail = |what: &str, e: whisper_rs::WhisperError| format!("whisper {what}: {e}");
    let mut context = WhisperContextParameters::default();
    context.use_gpu(r.use_gpu);
    let model = WhisperContext::new_with_params(r.model, context).map_err(|e| fail("cannot load the model", e))?;
    let mut state = model.create_state().map_err(|e| fail("cannot start", e))?;
    let mut p = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
    p.set_n_threads(std::thread::available_parallelism().map_or(1, |n| (n.get() / 2).clamp(1, 8)) as i32);
    p.set_language(Some(r.language.unwrap_or("auto")));
    p.set_print_progress(false);
    p.set_print_realtime(false);
    p.set_print_special(false);
    p.set_print_timestamps(false);
    let shared = control.clone();
    let report: Box<dyn FnMut(i32)> = Box::new(move |n| shared.set_percent(n));
    p.set_progress_callback_safe::<_, Box<dyn FnMut(i32)>>(report);
    let shared = control.clone();
    // boxed on purpose: whisper-rs 0.16 casts the user data to the closure type, which is only right for a box
    let abort: Box<dyn FnMut() -> bool> = Box::new(move || shared.should_abort());
    p.set_abort_callback_safe::<_, Box<dyn FnMut() -> bool>>(abort);
    state.full(p, r.pcm).map_err(|e| fail("failed", e))?;
    Ok(state
        .as_iter()
        .filter_map(|s| {
            let text = s.to_str_lossy().ok()?.into_owned();
            Some(Segment { start_cs: s.start_timestamp(), end_cs: s.end_timestamp(), text })
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpd(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("whisper_native_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn seg(start_cs: i64, end_cs: i64, text: &str) -> Segment {
        Segment { start_cs, end_cs, text: text.into() }
    }

    fn two_samples(_: &Path, pcm: &Path, _: &AtomicBool) -> Result<(), String> {
        std::fs::write(pcm, [0.5f32.to_le_bytes(), (-1.0f32).to_le_bytes()].concat()).map_err(|e| e.to_string())
    }

    fn job(out: &Path) -> Job<'_> {
        Job { src: Path::new("v.mp4"), model: Path::new("m.bin"), language: "auto", use_gpu: false, out_srt: out }
    }

    fn files(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn language_tags_become_whisper_codes() {
        assert_eq!(whisper_language("auto"), None);
        assert_eq!(whisper_language("lock"), None);
        assert_eq!(whisper_language("vi"), Some("vi"));
        assert_eq!(whisper_language("pt-BR"), Some("pt"));
    }

    #[test]
    fn cues_are_numbered_srt_and_blank_ones_are_dropped() {
        let s = srt(&[seg(0, 150, " Xin chào"), seg(150, 160, "  "), seg(360_000 + 6_105, 366_200, "two --> lines\nhere")]);
        assert_eq!(s, "1\n00:00:00,000 --> 00:00:01,500\nXin chào\n\n2\n01:01:01,050 --> 01:01:02,000\ntwo -> lines here\n\n");
    }

    #[test]
    fn the_decoder_writes_16k_mono_floats() {
        let a = decode_args(Path::new("in.mp4"), Path::new("out.pcm"));
        let a: Vec<_> = a.iter().map(|s| s.to_str().unwrap()).collect();
        assert_eq!(a, ["-hide_banner", "-nostdin", "-y", "-i", "in.mp4", "-vn", "-ac", "1", "-ar", "16000", "-f", "f32le", "out.pcm"]);
    }

    #[test]
    fn the_real_ffmpeg_decode_gives_samples() {
        let d = tmpd("decode");
        // 0.5 s of silence, 8 kHz mono 8-bit
        let mut wav = b"RIFF".to_vec();
        for part in [&4036u32.to_le_bytes()[..], b"WAVEfmt ", &16u32.to_le_bytes(), &[1, 0, 1, 0], &8000u32.to_le_bytes(), &8000u32.to_le_bytes(), &[1, 0, 8, 0], b"data", &4000u32.to_le_bytes(), &[128u8; 4000]] {
            wav.extend_from_slice(part);
        }
        let (src, pcm) = (d.join("-a b.wav"), d.join("a.pcm"));
        std::fs::write(&src, wav).unwrap();
        ffmpeg_decode(&src, &pcm, &AtomicBool::new(false)).unwrap();
        assert_eq!(samples(&pcm).unwrap().len(), 8000);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn whisper_cpp_refuses_a_file_that_is_not_a_model() {
        let d = tmpd("badmodel");
        let model = d.join("m.bin");
        std::fs::write(&model, b"not a model").unwrap();
        let r = whisper_cpp(&Request { model: &model, pcm: &[0.0; 16000], language: None, use_gpu: true }, &Arc::default());
        assert!(r.clone().is_err_and(|e| e.starts_with("whisper cannot load the model")), "{r:?}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn writes_the_srt_reports_progress_and_removes_the_audio_file() {
        let d = tmpd("ok");
        let out = d.join("v.srt");
        let engine = |r: &Request, c: &Arc<Control>| {
            assert_eq!((r.pcm, r.language, r.use_gpu), (&[0.5f32, -1.0][..], None, false));
            c.set_percent(40);
            std::thread::sleep(Duration::from_millis(200));
            Ok(vec![seg(0, 100, "hi")])
        };
        let mut seen = Vec::new();
        run(&job(&out), &AtomicBool::new(false), &AtomicBool::new(false), &mut |p| seen.push(p), &two_samples, engine).unwrap();
        assert_eq!(std::fs::read_to_string(&out).unwrap(), "1\n00:00:00,000 --> 00:00:01,000\nhi\n\n");
        assert_eq!(seen, [0.4, 1.0]);
        assert_eq!(files(&d), ["v.srt"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn cancel_stops_the_engine_and_leaves_nothing() {
        let d = tmpd("cancel");
        let out = d.join("v.srt");
        std::fs::write(&out, "").unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let theirs = cancel.clone();
        let engine = move |_: &Request, c: &Arc<Control>| {
            theirs.store(true, Ordering::SeqCst);
            while !c.should_abort() {
                std::thread::sleep(POLL);
            }
            Err("aborted".into())
        };
        let r = run(&job(&out), &cancel, &AtomicBool::new(false), &mut |_| {}, &two_samples, engine);
        assert_eq!(r, Err("transcription cancelled".into()));
        assert!(files(&d).is_empty(), "{:?}", files(&d));
        let _ = std::fs::remove_dir_all(&d);
    }

    // the encoder pass cannot be aborted from outside, so cancel must not wait for the engine
    #[test]
    fn cancel_returns_while_the_engine_is_still_busy_and_the_next_one_waits_for_it() {
        let d = tmpd("busy");
        let out = d.join("v.srt");
        let cancel = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let (theirs, finished) = (cancel.clone(), done.clone());
        let busy = move |_: &Request, _: &Arc<Control>| {
            theirs.store(true, Ordering::SeqCst);
            std::thread::sleep(Duration::from_secs(3));
            finished.store(true, Ordering::SeqCst);
            Err("aborted".into())
        };
        let started = std::time::Instant::now();
        let r = run(&job(&out), &cancel, &AtomicBool::new(false), &mut |_| {}, &two_samples, busy);
        assert_eq!(r, Err("transcription cancelled".into()));
        assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
        let next = move |_: &Request, _: &Arc<Control>| {
            assert!(done.load(Ordering::SeqCst), "two engines ran at once");
            Ok(vec![seg(0, 100, "hi")])
        };
        run(&job(&out), &AtomicBool::new(false), &AtomicBool::new(false), &mut |_| {}, &two_samples, next).unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn nothing_starts_while_recording_and_the_engine_stands_still() {
        let d = tmpd("pause");
        let out = d.join("v.srt");
        let paused = Arc::new(AtomicBool::new(true));
        let decoded = AtomicBool::new(false);
        let decode = |s: &Path, p: &Path, c: &AtomicBool| {
            assert!(!paused.load(Ordering::SeqCst), "decoded while recording");
            decoded.store(true, Ordering::SeqCst);
            two_samples(s, p, c)
        };
        let checks = Arc::new(AtomicI32::new(0));
        let (theirs, counted) = (paused.clone(), checks.clone());
        let entered = Arc::new(AtomicBool::new(false));
        let inside = entered.clone();
        let engine = move |_: &Request, c: &Arc<Control>| {
            theirs.store(true, Ordering::SeqCst);
            inside.store(true, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(200));
            assert!(!c.should_abort());
            counted.fetch_add(1, Ordering::SeqCst);
            assert!(!theirs.load(Ordering::SeqCst), "the abort check returned during a recording");
            Ok(vec![seg(0, 100, "hi")])
        };
        std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(Duration::from_millis(200));
                assert!(!decoded.load(Ordering::SeqCst));
                paused.store(false, Ordering::SeqCst);
                // the engine may first wait for another test's engine
                while !entered.load(Ordering::SeqCst) {
                    std::thread::sleep(POLL);
                }
                std::thread::sleep(Duration::from_millis(600));
                paused.store(false, Ordering::SeqCst);
            });
            run(&job(&out), &AtomicBool::new(false), &paused, &mut |_| {}, &decode, engine).unwrap();
        });
        assert_eq!(checks.load(Ordering::SeqCst), 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn an_engine_failure_or_silence_is_an_error_without_a_file() {
        let d = tmpd("fail");
        let out = d.join("v.srt");
        type Plain = fn(&Request, &Arc<Control>) -> Result<Vec<Segment>, String>;
        let go = |engine: Plain| run(&job(&out), &AtomicBool::new(false), &AtomicBool::new(false), &mut |_| {}, &two_samples, engine);
        assert_eq!(go(|_, _| Err("boom".into())), Err("boom".into()));
        assert_eq!(go(|_, _| Ok(Vec::new())), Err("whisper produced no subtitles".into()));
        assert_eq!(go(|_, _| panic!("x")), Err("whisper crashed".into()));
        assert!(files(&d).is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_engine_runs_at_background_priority() {
        #[cfg(target_os = "linux")]
        {
            let d = tmpd("nice");
            let out = d.join("v.srt");
            let engine = |_: &Request, _: &Arc<Control>| {
                // SAFETY: plain syscalls with no pointers
                let nice = unsafe { libc::getpriority(libc::PRIO_PROCESS, libc::syscall(libc::SYS_gettid) as libc::id_t) };
                assert!(nice >= 10, "{nice}");
                Ok(vec![seg(0, 1, "a")])
            };
            run(&job(&out), &AtomicBool::new(false), &AtomicBool::new(false), &mut |_| {}, &two_samples, engine).unwrap();
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}
