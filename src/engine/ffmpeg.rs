use super::ffmpeg_args::{
    build_args, build_args_piped, software_load_args, video_codec_args_sized, video_filter, cached_software, cached_vaapi, encoder_name, software_name, vaapi_input_args, vaapi_nodes, Encoder, InputCaps, SoftwareCache, VaapiCache,
    SOFTWARE, VAAPI, VAAPI_FILTER,
};
use super::CaptureSource;
use super::Recorder;
#[cfg(unix)]
use super::video_input::pipe::attach_fd3;
#[cfg(windows)]
use super::video_input::pipe::{NamedPipeWriter, FD3};
#[cfg(any(unix, windows))]
use super::video_input::pipe::VideoWriter;
use crate::audio::capture::AudioPipeline;
use crate::platform::process::{no_window, SpawnTied};
use crate::settings::{AudioSource, Codec, Settings};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const NOT_FOUND: &str = "ffmpeg not found on PATH";

fn command(program: &str) -> Command {
    let mut c = Command::new(crate::platform::tools::program(program));
    no_window(&mut c);
    // kill-on-parent-exit comes from platform::process::SpawnTied (spawner thread), see the Linux port ledger
    c
}

#[cfg(windows)]
fn has_gfxcapture(help: &str) -> bool {
    help.contains("Filter gfxcapture")
}

/// Whether this ffmpeg can capture a window (`gfxcapture`, ffmpeg 8+). Only `true` is cached: a failed probe may be transient.
#[cfg(windows)]
pub fn gfxcapture_available() -> bool {
    static OK: OnceLock<bool> = OnceLock::new();
    if OK.get().is_some() {
        return true;
    }
    let out = command("ffmpeg").args(["-hide_banner", "-h", "filter=gfxcapture"]).stdin(Stdio::null()).stderr(Stdio::null()).output();
    let ok = out.is_ok_and(|o| has_gfxcapture(&String::from_utf8_lossy(&o.stdout)));
    if ok {
        let _ = OK.set(true);
    }
    ok
}

/// The kill-on-close job object (Windows). Off Windows the children are tied to us by `platform::process::spawn`.
#[cfg(windows)]
mod job {
    use std::os::windows::io::AsRawHandle;
    use std::process::Child;
    use std::sync::OnceLock;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    struct Job(HANDLE);
    // A job handle is a plain kernel handle, usable from any thread.
    unsafe impl Send for Job {}
    unsafe impl Sync for Job {}

    /// One job for the whole process, never closed: Windows closes it when we die (even killed), and that kills
    /// every ffmpeg in it. Without this a hidden ffmpeg started with no audio pipe (stops only on `q`) records forever.
    fn kill_on_close_job() -> Option<&'static Job> {
        static JOB: OnceLock<Option<Job>> = OnceLock::new();
        JOB.get_or_init(|| unsafe {
            let h = CreateJobObjectW(None, PCWSTR::null()).ok()?;
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let size = std::mem::size_of_val(&info) as u32;
            if SetInformationJobObject(h, JobObjectExtendedLimitInformation, std::ptr::from_ref(&info).cast(), size).is_err() {
                let _ = CloseHandle(h);
                return None;
            }
            Some(Job(h))
        })
        .as_ref()
    }

    /// Puts `child` in the process-wide kill-on-close job, so it dies with us even if we are killed.
    /// Call right after `spawn()`; also used by the editor for its ffmpeg and curl children.
    /// True = the child is in the job. Callers that ignore it: best effort, only crash-orphan protection is lost.
    pub(crate) fn assign_to_kill_on_close_job(child: &Child) -> bool {
        kill_on_close_job().is_some_and(|job| unsafe { AssignProcessToJobObject(job.0, HANDLE(child.as_raw_handle())) }.is_ok())
    }
}

#[cfg(windows)]
pub(crate) use job::assign_to_kill_on_close_job;

/// No job object off Windows: children are tied to us by `platform::process::spawn_tied`; callers ignore the result.
#[cfg(not(windows))]
pub(crate) fn assign_to_kill_on_close_job(_child: &Child) -> bool {
    false
}

fn spawn_err(e: std::io::Error) -> String {
    if e.kind() == ErrorKind::NotFound {
        NOT_FOUND.into()
    } else {
        format!("failed to start ffmpeg: {e}")
    }
}

/// Encoder probe argv. A synthetic source: ddagrab blocks forever without desktop access (spec F-1).
pub fn probe_args(codec: Codec, enc: Encoder) -> Vec<String> {
    if enc != Encoder::Software && !cfg!(windows) {
        return hardware_trial_args(encoder_name(codec, enc), None);
    }
    trial_args(encoder_name(codec, enc))
}

/// A hardware trial on Linux and macOS encodes this many frames of a 1080p30 source: a stall like the NVENC one (a
/// driver that holds frames back, an encoder far below real time) shows as a long run, not as one passing frame.
const TRIAL_FRAMES: u32 = 60;
const TRIAL_FPS: u32 = 30;
/// Process start, driver and device initialisation come on top of the 2 s of content the trial encodes.
const TRIAL_STARTUP: Duration = Duration::from_millis(2500);

/// How long a hardware trial may run before it counts as slower than real time (and is killed): the content's own
/// duration plus the start-up allowance, never more than the caller's deadline.
fn trial_budget(timeout: Duration) -> Duration {
    (Duration::from_secs_f64(f64::from(TRIAL_FRAMES) / f64::from(TRIAL_FPS)) + TRIAL_STARTUP).min(timeout)
}

/// The realistic-size trial argv: the same shape as a recording (1080p, 30 fps, no B-frames, NVENC `-delay 0`), on
/// `vaapi_node` through the recording's own `-vaapi_device` and filter tail when it is given.
fn hardware_trial_args(name: &str, vaapi_node: Option<&Path>) -> Vec<String> {
    let mut a: Vec<String> = vec!["-hide_banner".into()];
    if let Some(node) = vaapi_node {
        a.extend(vaapi_input_args(node));
    }
    a.extend(["-f", "lavfi", "-i"].map(String::from));
    a.push(format!("testsrc2=size=1920x1080:rate={TRIAL_FPS}"));
    a.extend(["-frames:v".to_string(), TRIAL_FRAMES.to_string()]);
    if vaapi_node.is_some() {
        a.extend(["-vf", VAAPI_FILTER].map(String::from));
    }
    a.extend(["-c:v", name, "-bf", "0"].map(String::from));
    if name.ends_with("_nvenc") {
        a.extend(["-delay", "0"].map(String::from));
    }
    a.extend(["-f", "null", "-"].map(String::from));
    a
}

/// The probe argv for an encoder given by name (the software candidates are tried by name).
fn trial_args(name: &str) -> Vec<String> {
    ["-hide_banner", "-f", "lavfi", "-i", "testsrc2=size=256x256:rate=1", "-frames:v", "1", "-c:v", name, "-f", "null", "-"]
        .map(String::from)
        .to_vec()
}

pub const NO_SOFTWARE_ENCODER: &str = "This ffmpeg has no software video encoder for this format (libx264, libopenh264 or libx265)"; // tr

/// The software encoder this ffmpeg can run for `codec`, found by trial-encoding one frame with each candidate of
/// `ffmpeg_args::software_name` in order and remembered for the process (`encoder_name` then returns it). Only a success
/// is cached: a spawn failure or timeout may be transient.
pub fn software_encoder(codec: Codec) -> Result<&'static str, String> {
    software_encoder_with(&SOFTWARE, codec, &|n| trial_one(ffmpeg_program(), n, PROBE_TIMEOUT))
}

fn software_encoder_with(cache: &SoftwareCache, codec: Codec, trial: &dyn Fn(&str) -> Result<bool, String>) -> Result<&'static str, String> {
    static LOCK: Mutex<()> = Mutex::new(()); // one trial run per codec at a time; the answer is cached right after
    let _guard = LOCK.lock();
    if let Some(n) = cached_software(cache, codec) {
        return Ok(n);
    }
    let failure = Mutex::new(None);
    let found = software_name(codec, &|n| match trial(n) {
        Ok(ok) => ok,
        Err(e) => {
            if let Ok(mut f) = failure.lock() {
                *f = Some(e);
            }
            false
        }
    });
    match (found, failure.into_inner().ok().flatten()) {
        (Some(n), _) => {
            if let Ok(mut m) = cache.lock() {
                m.retain(|(c, _)| *c != codec);
                m.push((codec, n));
            }
            Ok(n)
        }
        (None, Some(e)) => Err(e),
        (None, None) => Err(NO_SOFTWARE_ENCODER.into()),
    }
}

const PROBE_TIMEOUT: Duration = Duration::from_secs(20);

fn probe_one(codec: Codec, enc: Encoder) -> Result<bool, String> {
    probe_one_with(ffmpeg_program(), codec, enc, PROBE_TIMEOUT)
}

/// One probe run with a deadline: a wedged driver must not hang the Record button. The child is in the kill-on-close
/// job and is killed on timeout (a timeout counts as "does not work").
fn probe_one_with(program: &str, codec: Codec, enc: Encoder, timeout: Duration) -> Result<bool, String> {
    match enc {
        // the trial of the software candidates is the probe; its answer names the encoder `encoder_name` returns
        Encoder::Software => software_encoder_in(program, codec, timeout).map(|_| true),
        Encoder::Vaapi => vaapi_node_in(program, codec, timeout).map(|n| n.is_some()),
        // Windows keeps its one-frame trial; elsewhere an encoder slower than real time does not pass
        _ if cfg!(windows) => run_trial(program, probe_args(codec, enc), timeout),
        _ => run_trial(program, probe_args(codec, enc), trial_budget(timeout)),
    }
}

fn dri_nodes() -> Vec<PathBuf> {
    vaapi_nodes(&|| std::fs::read_dir("/dev/dri").map(|d| d.flatten().map(|e| e.path()).collect()).unwrap_or_default())
}

/// The render node VA-API records `codec` on, found by trial-encoding on each `/dev/dri/renderD*` in order (the first
/// that encodes at real time wins) and remembered for the process. A node that fails (the NVIDIA card of a two-GPU
/// machine has none) is skipped, not an error; only a spawn failure is.
fn vaapi_node_in(program: &str, codec: Codec, timeout: Duration) -> Result<Option<PathBuf>, String> {
    let nodes = dri_nodes();
    vaapi_node_with(&VAAPI, codec, &nodes, &|node| run_trial(program, hardware_trial_args(encoder_name(codec, Encoder::Vaapi), Some(node)), trial_budget(timeout)))
}

fn vaapi_node_with(cache: &VaapiCache, codec: Codec, nodes: &[PathBuf], trial: &dyn Fn(&Path) -> Result<bool, String>) -> Result<Option<PathBuf>, String> {
    if let Some(n) = cached_vaapi(cache, codec) {
        return Ok(Some(n));
    }
    for node in nodes {
        if trial(node)? {
            if let Ok(mut m) = cache.lock() {
                m.retain(|(c, _)| *c != codec);
                m.push((codec, node.clone()));
            }
            return Ok(Some(node.clone()));
        }
    }
    Ok(None)
}

fn software_encoder_in(program: &str, codec: Codec, timeout: Duration) -> Result<&'static str, String> {
    software_encoder_with(&SOFTWARE, codec, &|n| trial_one(program, n, timeout))
}

fn trial_one(program: &str, name: &str, timeout: Duration) -> Result<bool, String> {
    run_trial(program, trial_args(name), timeout)
}

fn run_trial(program: &str, args: Vec<String>, timeout: Duration) -> Result<bool, String> {
    let mut child = command(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn_tied()
        .map_err(spawn_err)?;
    assign_to_kill_on_close_job(&child);
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(st)) => return Ok(st.success()),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(25)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Ok(false);
            }
        }
    }
}

/// Forced encoders that passed a probe this session, per codec. Only successes are cached: a failure may be
/// transient (driver busy), so the next start probes again, like the Auto cache.
static FORCED_OK: Mutex<Vec<(Codec, Encoder)>> = Mutex::new(Vec::new());

/// `choose` for a forced preference with the deadline probe and the success cache; a spawn failure (ffmpeg missing)
/// is the same error Auto reports, not a silent fallback.
fn pick_forced(program: &str, s: &Settings, timeout: Duration, cache: &Mutex<Vec<(Codec, Encoder)>>) -> Result<(Encoder, Option<&'static str>), String> {
    if s.encoder == crate::settings::EncoderPref::Software {
        // `choose` never probes a forced Software: resolve the encoder here so `encoder_name` names one this ffmpeg has
        // (and HEVC without libx265 fails with the translated message, not ffmpeg's "Unknown encoder")
        software_encoder_in(program, s.codec, timeout)?;
    }
    let err = Mutex::new(None);
    let picked = super::choose(s.encoder, &|e| {
        if cache.lock().is_ok_and(|c| c.contains(&(s.codec, e))) {
            return true;
        }
        match probe_one_with(program, s.codec, e, timeout) {
            Ok(ok) => {
                if ok && e != Encoder::Software {
                    if let Ok(mut c) = cache.lock() {
                        c.push((s.codec, e));
                    }
                }
                ok
            }
            Err(e) => {
                if let Ok(mut slot) = err.lock() {
                    *slot = Some(e);
                }
                false
            }
        }
    });
    match err.into_inner().ok().flatten() {
        Some(e) => Err(e),
        None => Ok(picked),
    }
}

/// Only a hardware result is cached for the process: an Err or a Software fallback may be a transient
/// failure (driver busy, GPU resetting), so those are probed again on the next start.
fn probe_cached(
    cell: &OnceLock<Encoder>,
    label: &str,
    mut probe: impl FnMut(Encoder) -> Result<bool, String>,
) -> Result<Encoder, String> {
    if let Some(e) = cell.get() {
        return Ok(*e);
    }
    for enc in super::encoder_order(crate::settings::EncoderPref::Auto).iter().copied() {
        if probe(enc)? {
            if enc != Encoder::Software {
                let _ = cell.set(enc);
            }
            return Ok(enc);
        }
    }
    Err(format!("no working encoder for {label}"))
}

pub fn probe_encoder(codec: Codec) -> Result<Encoder, String> {
    static AV1: OnceLock<Encoder> = OnceLock::new();
    static HEVC: OnceLock<Encoder> = OnceLock::new();
    static H264: OnceLock<Encoder> = OnceLock::new();
    match codec {
        Codec::Hevc => probe_cached(&HEVC, "hevc", |e| probe_one(codec, e)),
        Codec::H264 => probe_cached(&H264, "h264", |e| probe_one(codec, e)),
        Codec::Av1 => probe_cached(&AV1, "av1", |e| probe_one(codec, e)),
    }
}

/// What trial encodes say about this machine; all false until asked.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CodecCaps {
    /// HEVC would be encoded on the CPU.
    pub software_only: bool,
    /// A GPU AV1 encoder works.
    pub av1_record: bool,
    /// libsvtav1 works (editor export).
    pub av1_export: bool,
    /// The trial encodes ran: a false above is an answer, not a blank.
    pub probed: bool,
}

/// Runs the trial encodes: call off the UI thread.
pub fn codec_caps() -> CodecCaps {
    CodecCaps {
        probed: true,
        software_only: matches!(probe_encoder(Codec::Hevc), Ok(Encoder::Software)),
        av1_record: matches!(probe_encoder(Codec::Av1), Ok(e) if e != Encoder::Software),
        av1_export: software_encoder(Codec::Av1).is_ok(),
    }
}

/// What the status line and "Encoder in use" say when a recording starts.
fn start_info(s: &Settings, enc: Encoder) -> String {
    if s.source == CaptureSource::AudioOnly {
        return "ffmpeg · aac".into();
    }
    info_text(s.codec, enc, s.fps)
}

fn info_text(codec: Codec, enc: Encoder, fps: u32) -> String {
    let mut t = format!("ffmpeg · {} · {fps} fps", encoder_name(codec, enc));
    if enc == Encoder::Software {
        t.push_str(" · software encoder — may drop frames at 4K");
    }
    if enc == Encoder::Vaapi {
        // two GPUs: say which node encodes
        if let Some(n) = super::ffmpeg_args::vaapi_node(codec).file_name() {
            t.push_str(&format!(" · {}", n.to_string_lossy()));
        }
    }
    t
}

pub(crate) fn with_note(mut info: String, note: Option<&str>) -> String {
    if let Some(n) = note {
        info.push_str(" · ");
        info.push_str(&crate::i18n::tr_known(n));
    }
    info
}

/// dshow's overrun message: the device delivered faster than ffmpeg encoded.
pub(crate) fn is_dropped_line(line: &str) -> bool {
    line.contains("real-time buffer") && line.contains("too full")
}

fn child_alive(child: &Mutex<Child>) -> bool {
    child.lock().is_ok_and(|mut c| matches!(c.try_wait(), Ok(None)))
}

/// Spans cut out of a pipe-fed recording (pause): sound is dropped and picture times close up, so the file holds neither.
#[derive(Default)]
pub(crate) struct Cuts(Mutex<Vec<(Instant, Option<Instant>)>>);

#[cfg_attr(not(target_os = "linux"), allow(dead_code))] // only the portal recorder pauses this way
impl Cuts {
    fn spans(&self) -> std::sync::MutexGuard<'_, Vec<(Instant, Option<Instant>)>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn pause(&self, now: Instant) {
        let mut s = self.spans();
        if s.last().is_none_or(|(_, end)| end.is_some()) {
            s.push((now, None));
        }
    }

    pub(crate) fn resume(&self, now: Instant) {
        if let Some((_, end @ None)) = self.spans().last_mut() {
            *end = Some(now);
        }
    }

    pub(crate) fn paused(&self) -> bool {
        self.spans().last().is_some_and(|(_, end)| end.is_none())
    }

    pub(crate) fn any(&self) -> bool {
        !self.spans().is_empty()
    }

    /// How much of `from..now` was cut.
    pub(crate) fn cut_since(&self, from: Instant, now: Instant) -> Duration {
        self.spans().iter().map(|&(a, b)| b.unwrap_or(now).min(now).saturating_duration_since(a.max(from))).sum()
    }
}

/// The sound pipe's writer: nothing while paused.
pub(crate) fn write_samples<W: Write>(pipe: &Mutex<Option<W>>, cuts: &Cuts, samples: &[f32]) {
    if cuts.paused() {
        return;
    }
    let bytes: Vec<u8> = samples.iter().flat_map(|f| f.to_le_bytes()).collect();
    if let Ok(mut g) = pipe.lock() {
        // ffmpeg died: drop silently, stop() reports its exit status.
        if g.as_mut().is_some_and(|w| w.write_all(&bytes).is_err()) {
            *g = None;
        }
    }
}

pub struct FfmpegRecorder {
    #[cfg_attr(not(any(unix, windows)), allow(dead_code))] // read by the frame pipe only
    cuts: Arc<Cuts>,
    child: Arc<Mutex<Child>>,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    audio: Option<AudioPipeline>,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    stderr_thread: Option<JoinHandle<()>>,
    /// When ffmpeg started pulling frames ("Stream mapping:"): time zero of sound and of timed video.
    #[cfg_attr(not(any(unix, windows)), allow(dead_code))] // read by the frame pipe only
    gate: Arc<OnceLock<Instant>>,
    dropped: Arc<AtomicBool>,
    lagged: Arc<AtomicBool>,
    info: String,
}

/// The ffmpeg every recording and device listing runs: the bare name `ffmpeg`, resolved on PATH by CreateProcess. The editor
/// (`export.rs`, `preview.rs`, `probe.rs`, `subtitles.rs`, `project.rs`, `adjust.rs`) passes the same literal "ffmpeg" to
/// `editor::cmd::command`, so there is one resolver (PATH) and no configured path anywhere.
pub fn ffmpeg_program() -> &'static str {
    "ffmpeg"
}

pub const SOFTWARE_H264: &str = "No GPU HEVC encoder: recording H.264"; // tr
pub const SOFTWARE_30_FPS: &str = "No GPU encoder: recording at 30 fps"; // tr

/// The CPU cannot be trusted with 60 fps: a rate nobody chose drops to 30 for the software encoder.
pub(crate) fn tune_software(s: &mut Settings, enc: Encoder) -> Option<&'static str> {
    if enc != Encoder::Software || !s.fps_auto || s.fps <= 30 || s.source == CaptureSource::AudioOnly {
        return None;
    }
    s.fps = 30;
    Some(SOFTWARE_30_FPS)
}

pub const REDUCED_FPS: &str = "The encoder cannot keep up at this size: recording at 30 fps"; // tr
pub const REDUCED_SIZE: &str = "The encoder cannot keep up: recording at a smaller size"; // tr
pub const FELL_BEHIND: &str = "The encoder fell behind while recording: the video may stutter"; // tr
pub const MAY_DROP: &str = "The encoder may not keep up at this size: frames can be lost"; // tr

/// `size` shrunk to fit 1920x1080, even sides.
pub(crate) fn fit_1080((w, h): (u32, u32)) -> (u32, u32) {
    let k = (1920.0 / f64::from(w)).min(1080.0 / f64::from(h)).min(1.0);
    let even = |v: u32| (((f64::from(v) * k).round() as u32) & !1).max(2);
    (even(w), even(h))
}

/// Lowers `s` until `holds(output size, fps)`: first the frame rate (only one nobody chose), then the size (only where
/// the filter can scale). 1080p30 and below needs no test: the encoder probe proved it.
pub(crate) fn fit_rate_with(s: &mut Settings, size: (u32, u32), can_scale: bool, holds: &dyn Fn((u32, u32), u32) -> bool) -> Option<&'static str> {
    let pixels = |(w, h): (u32, u32), fps: u32| u64::from(w) * u64::from(h) * u64::from(fps);
    let proven = pixels((1920, 1080), TRIAL_FPS);
    if pixels(size, s.fps) <= proven {
        return None;
    }
    let low = if s.fps_auto { s.fps.min(TRIAL_FPS) } else { s.fps };
    let small = if can_scale { fit_1080(size) } else { size };
    let mut steps = vec![(size, s.fps), (size, low), (small, low)];
    steps.dedup();
    let passed = steps.iter().copied().find(|&(sz, fps)| pixels(sz, fps) <= proven || holds(sz, fps));
    // nothing holds: a chosen rate is not worth overriding for a guess; an unchosen one takes the lightest step
    let (to, fps) = passed.unwrap_or(if s.fps_auto { (small, low) } else { (size, s.fps) });
    let note = match passed {
        None => Some(MAY_DROP),
        _ if to != size => Some(REDUCED_SIZE),
        _ if fps != s.fps => Some(REDUCED_FPS),
        _ => None,
    };
    s.fps = fps;
    s.scale_to = (to != size).then_some(to);
    note
}

/// Frames per second between the first and the last progress report that had frames; `None` under 0.3 s of them.
pub(crate) fn sustained_fps(samples: &[(Duration, u64)]) -> Option<f64> {
    let mut with = samples.iter().filter(|(_, f)| *f > 0);
    let (first, last) = (with.next()?, with.next_back()?);
    let secs = last.0.checked_sub(first.0)?.as_secs_f64();
    (secs >= 0.3).then(|| (last.1.saturating_sub(first.1)) as f64 / secs)
}

/// The argv of a trial at the real size and rate: the recording's filter and encoder settings on a synthetic BGR source
/// (eight pictures a second apart, looped: they differ like moving content and cost nothing to make).
fn rate_trial_args(s: &Settings, enc: Encoder, (w, h): (u32, u32), to: (u32, u32), fps: u32) -> Vec<String> {
    let mut a: Vec<String> = ["-hide_banner", "-v", "error"].map(String::from).to_vec();
    let vaapi = enc == Encoder::Vaapi;
    if vaapi {
        a.extend(vaapi_input_args(&super::ffmpeg_args::vaapi_node(s.codec)));
    }
    a.extend(["-f".into(), "lavfi".into(), "-i".into(), format!("testsrc2=size={w}x{h}:rate=1,format=bgr0,loop=loop=-1:size=8,setpts=N/{fps}/TB")]);
    a.extend(["-r".into(), fps.to_string(), "-frames:v".into(), (fps * 2).to_string()]);
    // lavfi frames are in system memory, so the Windows download step does not apply
    if let Some(f) = video_filter(false, vaapi, false, enc, Some((w, h)), (to != (w, h)).then_some(to)) {
        a.extend(["-vf".to_string(), f]);
    }
    a.extend(video_codec_args_sized(s.codec, s.quality, enc, (to.0, to.1, fps)));
    a.extend(software_load_args(s, enc));
    a.extend(["-bf", "0"].map(String::from));
    if enc == Encoder::Nvenc {
        a.extend(["-delay", "0"].map(String::from));
    }
    a.extend(["-progress", "pipe:1", "-stats_period", "0.1", "-f", "null", "-"].map(String::from));
    a
}

/// The zero-copy QSV chain on an uploaded D3D11 frame: whether this driver can map it (the recording would otherwise
/// fail to start).
fn qsv_zero_copy_args(codec: Codec) -> Vec<String> {
    let mut a: Vec<String> = ["-hide_banner", "-v", "error", "-init_hw_device", "d3d11va=d", "-filter_hw_device", "d", "-f", "lavfi", "-i"].map(String::from).to_vec();
    a.extend(["testsrc2=size=1920x1080:rate=30,format=bgra", "-frames:v", "8", "-vf"].map(String::from));
    a.push(format!("hwupload=extra_hw_frames=16,{}", super::ffmpeg_args::QSV_FILTER));
    a.extend(["-c:v", encoder_name(codec, Encoder::Qsv), "-f", "null", "-"].map(String::from));
    a
}

/// Start-up allowance plus twice the trial's two seconds: an encoder at half speed or worse is killed.
const RATE_TRIAL_BUDGET: Duration = Duration::from_millis(6500);

/// True when the trial finishes in time and, once running, encodes at `fps` or more.
fn rate_trial(program: &str, args: Vec<String>, fps: u32) -> bool {
    let Ok(mut child) = command(program).args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn_tied() else { return false };
    assign_to_kill_on_close_job(&child);
    let Some(out) = child.stdout.take() else { return false };
    let t0 = Instant::now();
    let reader = std::thread::spawn(move || {
        BufReader::new(out).lines().map_while(Result::ok).filter_map(|l| Some((t0.elapsed(), l.strip_prefix("frame=")?.trim().parse().ok()?))).collect::<Vec<(Duration, u64)>>()
    });
    let ok = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st.success(),
            Ok(None) if t0.elapsed() < RATE_TRIAL_BUDGET => std::thread::sleep(Duration::from_millis(25)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
        }
    };
    let samples = reader.join().unwrap_or_default();
    ok && sustained_fps(&samples).is_none_or(|r| r >= f64::from(fps))
}

/// `fit_rate_with` against real trial encodes, each remembered for the process so every part of a recording (and the next
/// recording) gets the same answer without the wait.
pub(crate) fn fit_rate(program: &str, s: &mut Settings, enc: Encoder, size: Option<(u32, u32)>) -> Option<&'static str> {
    static SEEN: Mutex<Vec<(Vec<String>, bool)>> = Mutex::new(Vec::new());
    let size = size.filter(|_| s.game.is_none() && s.source != CaptureSource::AudioOnly)?;
    // NVENC and AMF take the Windows capture's GPU frames as they are: there is nothing to scale them with
    let can_scale = !(cfg!(windows) && matches!(enc, Encoder::Nvenc | Encoder::Amf));
    let base = s.clone();
    fit_rate_with(s, size, can_scale, &|to, fps| {
        let args = rate_trial_args(&base, enc, size, to, fps);
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, ok)) = seen.iter().find(|(a, _)| *a == args) {
            return *ok;
        }
        let ok = rate_trial(program, args.clone(), fps);
        seen.push((args, ok));
        ok
    })
}

/// A key=value line of `-progress` (they share stderr with ffmpeg's messages).
pub(crate) fn is_progress_line(line: &str) -> bool {
    const KEYS: [&str; 11] = ["frame", "fps", "bitrate", "total_size", "out_time_us", "out_time_ms", "out_time", "dup_frames", "drop_frames", "speed", "progress"];
    line.split_once('=').is_some_and(|(k, _)| KEYS.contains(&k) || k.starts_with("stream_"))
}

/// What the progress lines of a running recording say about keeping up.
#[derive(Default)]
pub(crate) struct Health {
    out_us: u64,
    frames: u64,
}

impl Health {
    /// True when `line` shows the recording falling behind: under 0.9x real time after 10 s, or over 5 % of frames dropped.
    pub(crate) fn line(&mut self, line: &str) -> bool {
        let Some((key, v)) = line.split_once('=') else { return false };
        let v = v.trim();
        match key {
            "out_time_us" => self.out_us = v.parse().unwrap_or(self.out_us),
            "frame" => self.frames = v.parse().unwrap_or(self.frames),
            "speed" => return self.out_us > 10_000_000 && v.trim_end_matches('x').parse::<f64>().is_ok_and(|s| s < 0.9),
            "drop_frames" => return self.frames >= 300 && v.parse::<u64>().is_ok_and(|d| d * 20 > self.frames),
            _ => {}
        }
        false
    }
}

pub const AV1_UNAVAILABLE: &str = "No GPU AV1 encoder: recording with the default codec"; // tr

pub const NVENC_FAILED: &str = "NVIDIA encoder failed to start (a driver update may fix it): using another encoder"; // tr
pub const HARDWARE_FAILED: &str = "Hardware encoder failed to start: recording on the CPU"; // tr

/// Automatic choice skips an encoder that fails its trial; say so when the machine has the hardware for it.
pub(crate) fn fallback_note(enc: Encoder, nvidia: bool, gpu: bool) -> Option<&'static str> {
    match enc {
        Encoder::Nvenc => None,
        _ if nvidia => Some(NVENC_FAILED),
        Encoder::Software if gpu => Some(HARDWARE_FAILED),
        _ => None,
    }
}

/// An NVIDIA driver is installed (the files only its driver puts there).
fn nvidia_present() -> bool {
    if cfg!(windows) {
        std::env::var_os("SystemRoot").is_some_and(|r| Path::new(&r).join("System32").join("nvEncodeAPI64.dll").exists())
    } else {
        cfg!(target_os = "linux") && Path::new("/proc/driver/nvidia/version").exists()
    }
}

/// A GPU with a hardware encoder ffmpeg could use: an AMD driver on Windows, a render node on Linux.
fn gpu_present() -> bool {
    if cfg!(windows) {
        nvidia_present() || std::env::var_os("SystemRoot").is_some_and(|r| Path::new(&r).join("System32").join("amfrt64.dll").exists())
    } else {
        cfg!(target_os = "linux") && !dri_nodes().is_empty()
    }
}

type Choice = Result<(Encoder, Option<&'static str>), String>;

/// The encoder for `s` before anything is started, and `s` with the codec that will really be recorded.
pub(crate) fn choose_encoder(s: &Settings) -> Result<(Settings, Encoder, Option<String>), String> {
    let (s, enc, note) = resolve_with(s, &encoder_for)?;
    let failed = (s.encoder == crate::settings::EncoderPref::Auto && s.source != CaptureSource::AudioOnly).then(|| fallback_note(enc, nvidia_present(), gpu_present())).flatten();
    let notes: Vec<&str> = note.into_iter().chain(failed).collect();
    Ok((s, enc, (!notes.is_empty()).then(|| notes.join(" · "))))
}

/// AV1 records on a GPU or not at all; a codec nobody chose is H.264 rather than HEVC on the CPU.
fn resolve_with(s: &Settings, choose: &dyn Fn(&Settings) -> Choice) -> Result<(Settings, Encoder, Option<&'static str>), String> {
    let mut s = s.clone();
    let mut codec_note = None;
    if s.codec == Codec::Av1 {
        match choose(&s) {
            Ok((e, note)) if e != Encoder::Software => return Ok((s, e, note)),
            _ => {
                s.codec = Codec::Hevc;
                s.codec_auto = true;
                codec_note = Some(AV1_UNAVAILABLE);
            }
        }
    }
    let mut picked = choose(&s);
    if s.codec_auto && s.codec == Codec::Hevc && !matches!(picked, Ok((e, _)) if e != Encoder::Software) {
        s.codec = Codec::H264;
        picked = choose(&s);
        codec_note = codec_note.or(Some(SOFTWARE_H264));
    }
    let (enc, note) = picked?;
    Ok((s, enc, codec_note.or(note)))
}

/// The probed encoder for `s.codec`, or the forced one with a fallback notice.
fn encoder_for(s: &Settings) -> Choice {
    if s.encoder == crate::settings::EncoderPref::Auto {
        return Ok((probe_encoder(s.codec)?, None));
    }
    pick_forced(ffmpeg_program(), s, PROBE_TIMEOUT, &FORCED_OK)
}

/// ffmpeg 9.1 refuses `-thread_queue_size` before an input (exit 234); 9.0 takes it, and its queue is only 8 packets
/// without it. So the argument lists carry it and it is dropped for an ffmpeg that says no (asked once per program).
pub(crate) fn fit_input_queue(program: &str, args: &mut Vec<String>) {
    static ANSWERS: Mutex<Vec<(String, bool)>> = Mutex::new(Vec::new());
    if !args.iter().any(|a| a == "-thread_queue_size") {
        return;
    }
    let mut answers = ANSWERS.lock().unwrap_or_else(|e| e.into_inner());
    let takes = match answers.iter().find(|(p, _)| p == program) {
        Some((_, takes)) => *takes,
        None => {
            let trial = ["-v", "error", "-thread_queue_size", "8", "-f", "lavfi", "-i", "nullsrc=d=0.04", "-f", "null", "-"];
            // a spawn failure is left for the real start to report, and not remembered
            let Ok(takes) = run_trial(program, trial.map(String::from).to_vec(), PROBE_TIMEOUT) else { return };
            answers.push((program.to_string(), takes));
            takes
        }
    };
    if !takes {
        while let Some(i) = args.iter().position(|a| a == "-thread_queue_size") {
            args.drain(i..(i + 2).min(args.len()));
        }
    }
}

pub const GDI_CAPTURE: &str = "Direct3D screen capture is not available: recording with GDI capture"; // tr

/// One frame from Desktop Duplication: fails where the GPU offers no D3D11 capture (virtual machines).
fn d3d11_trial_args() -> Vec<String> {
    ["-hide_banner", "-v", "error", "-f", "lavfi", "-i", "ddagrab=output_idx=0:framerate=30", "-frames:v", "1", "-vf", "hwdownload,format=bgra", "-f", "null", "-"]
        .map(String::from)
        .to_vec()
}

const D3D11_TRIAL_TIMEOUT: Duration = Duration::from_secs(5);

/// Only a success is remembered: a locked or switching desktop fails for a while, too.
pub(crate) fn d3d11_capture_works(program: &str) -> bool {
    static OK: AtomicBool = AtomicBool::new(false);
    // a spawn failure is left for the real start to report
    let ok = OK.load(Ordering::SeqCst) || run_trial(program, d3d11_trial_args(), D3D11_TRIAL_TIMEOUT).unwrap_or(true);
    OK.store(ok, Ordering::SeqCst);
    ok
}

pub const GDI_WINDOW_CAPTURE: &str = "Direct3D screen capture is not available: recording with GDI capture. Title bars and menus of some apps can be black"; // tr

/// Sets `s.gdi` for a screen, area or window recording when Direct3D capture does not work, and returns the note that
/// says so. `primary`: the primary display's size; `monitor`: a monitor's x, y, width and height. Games are left alone.
fn capture_fallback(s: &mut Settings, works: &dyn Fn() -> bool, primary: Option<(u32, u32)>, monitor: &dyn Fn(u64) -> Option<(i32, i32, u32, u32)>) -> Option<&'static str> {
    use super::ffmpeg_args::Gdi;
    if s.game.is_some() {
        return None;
    }
    let target = match s.source {
        CaptureSource::Fullscreen => Some(Gdi::Desktop(primary.map(|(w, h)| (0, 0, w & !1, h & !1)))),
        CaptureSource::Area { hmonitor, crop: [l, t, r, b] } => monitor(hmonitor).map(|(x, y, w, h)| {
            let side = |full: u32, cut: u32| full.saturating_sub(cut) & !1;
            Gdi::Desktop(Some((x + l as i32, y + t as i32, side(w, l + r), side(h, t + b))))
        }),
        CaptureSource::Window { hwnd } => Some(Gdi::Window(hwnd)),
        _ => return None,
    };
    if works() {
        return None;
    }
    s.gdi = target;
    target.map(|t| if matches!(t, Gdi::Window(_)) { GDI_WINDOW_CAPTURE } else { GDI_CAPTURE })
}

#[cfg(windows)]
fn monitor_rect(hmonitor: u64) -> Option<(i32, i32, u32, u32)> {
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, HMONITOR, MONITORINFO};
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    // SAFETY: `mi` is sized as the call expects; a stale handle makes it return false
    let ok = unsafe { GetMonitorInfoW(HMONITOR(hmonitor as *mut _), &mut mi) }.as_bool();
    let r = mi.rcMonitor;
    ok.then(|| (r.left, r.top, (r.right - r.left).max(0) as u32, (r.bottom - r.top).max(0) as u32))
}

#[cfg(not(windows))]
fn monitor_rect(_hmonitor: u64) -> Option<(i32, i32, u32, u32)> {
    None
}

pub fn start(s: &Settings, out: &Path) -> Result<FfmpegRecorder, String> {
    let (mut s, enc, note) = choose_encoder(s)?;
    let gdi = if cfg!(windows) { capture_fallback(&mut s, &|| d3d11_capture_works(ffmpeg_program()), crate::platform::primary_size(), &monitor_rect) } else { None };
    let slow = tune_software(&mut s, enc);
    let size = known_size(&s);
    let rate = fit_rate(ffmpeg_program(), &mut s, enc, size);
    s.qsv_zero_copy = cfg!(windows) && enc == Encoder::Qsv && run_trial(ffmpeg_program(), qsv_zero_copy_args(s.codec), PROBE_TIMEOUT).unwrap_or(false);
    let mut r = start_with(ffmpeg_program(), enc, &s, out)?;
    r.add_note(note.as_deref());
    r.add_note(slow);
    r.add_note(rate);
    r.add_note(gdi.map(crate::i18n::tr).as_deref());
    Ok(r)
}

/// The captured size where it is known before ffmpeg starts: a camera's format, the primary display on Windows. (x11grab
/// takes the whole X screen without telling us; the Wayland path knows its stream size.)
fn known_size(s: &Settings) -> Option<(u32, u32)> {
    match &s.source {
        CaptureSource::Device { fmt, .. } => fmt.as_ref().map(|f| (f.w, f.h)),
        CaptureSource::Fullscreen if cfg!(windows) => crate::platform::primary_size(),
        _ => None,
    }
}

impl FfmpegRecorder {
    #[cfg(any(unix, windows))]
    pub(crate) fn cuts(&self) -> Arc<Cuts> {
        self.cuts.clone()
    }

    #[cfg(any(unix, windows))]
    pub(crate) fn gate(&self) -> Arc<OnceLock<Instant>> {
        self.gate.clone()
    }

    /// Appends a status note (encoder fallback, engine override) to the one-line description.
    pub(crate) fn add_note(&mut self, note: Option<&str>) {
        self.info = with_note(std::mem::take(&mut self.info), note);
    }
}

/// shortcut: GetWindowRect/GetMonitorInfoW values become ddagrab offsets unconverted. Exact only if the process is
/// per-monitor DPI aware (no manifest or build.rs setting; only winit's runtime default, unverified); upgrade: convert
/// with the monitor DPI if the fallback is offset on scaled displays.
/// The window rect relative to the primary monitor when `hwnd` sits on it (for the ddagrab window fallback).
#[cfg(windows)]
fn window_on_primary(hwnd: u64) -> Option<(i32, i32, u32, u32)> {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
    const MONITORINFOF_PRIMARY: u32 = 1;
    let h = HWND(hwnd as *mut _);
    unsafe {
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let mut r = RECT::default();
        if !GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut mi).as_bool() || mi.dwFlags & MONITORINFOF_PRIMARY == 0 {
            return None;
        }
        GetWindowRect(h, &mut r).ok()?;
        let m = mi.rcMonitor;
        let (l, t) = (r.left.max(m.left), r.top.max(m.top));
        let (w, ht) = (r.right.min(m.right) - l, r.bottom.min(m.bottom) - t);
        (w > 0 && ht > 0).then(|| (l - m.left, t - m.top, w as u32, ht as u32))
    }
}

/// No window capture off Windows yet: the capture backends of L1/L2 bring their own caps.
#[cfg(not(windows))]
fn input_caps(_s: &Settings) -> InputCaps {
    InputCaps::default()
}

#[cfg(windows)]
fn input_caps(s: &Settings) -> InputCaps {
    let hwnd = match (&s.source, &s.game) {
        (_, Some(g)) => Some(g.hwnd as u64),
        (CaptureSource::Window { hwnd }, None) => Some(*hwnd),
        _ => None,
    };
    let needs_gfx = hwnd.is_some() || matches!(s.source, CaptureSource::Area { .. });
    let gfxcapture = s.game.map_or(needs_gfx && gfxcapture_available(), |g| g.window);
    InputCaps { gfxcapture, window_on_primary: if gfxcapture { None } else { hwnd.and_then(window_on_primary) } }
}

pub fn start_with(program: &str, enc: Encoder, s: &Settings, out: &Path) -> Result<FfmpegRecorder, String> {
    start_inner(program, enc, s, out, None).map(|(r, _)| r)
}

/// `start_with` for a frame source that feeds ffmpeg itself: `video_in` (see `video_input::pipe::args`) replaces the
/// capture input and reads fd 3. Returns the recorder and the write end of that pipe; the caller's writer thread owns
/// it, and dropping it ends the video input (so a clean stop is: stop writing, drop the writer, `Recorder::stop`).
#[cfg(any(unix, windows))]
pub fn start_with_pipe(program: &str, enc: Encoder, s: &Settings, out: &Path, video_in: Vec<String>) -> Result<(FfmpegRecorder, VideoWriter), String> {
    let (rec, writer) = start_inner(program, enc, s, out, Some(video_in))?;
    Ok((rec, writer.ok_or("the video pipe was not created")?))
}

fn start_inner(program: &str, enc: Encoder, s: &Settings, out: &Path, video_in: Option<Vec<String>>) -> Result<(FfmpegRecorder, Option<VideoWriter>), String> {
    let with_audio = s.audio != AudioSource::None || s.source == CaptureSource::AudioOnly;
    let mut args = match &video_in {
        Some(v) => build_args_piped(s, enc, with_audio, out, v.clone())?,
        None => build_args(s, enc, with_audio, out, &input_caps(s))?,
    };
    fit_input_queue(program, &mut args);
    // Windows has no fd 3: a named pipe takes its place in the argv
    #[cfg(windows)]
    let mut feed = None;
    #[cfg(windows)]
    if video_in.is_some() {
        let watch = Arc::new(OnceLock::<std::sync::Weak<Mutex<Child>>>::new());
        let w = watch.clone();
        let running = move || {
            let c = w.get().and_then(std::sync::Weak::upgrade)?;
            let mut c = c.lock().ok()?;
            matches!(c.try_wait(), Ok(None)).then(|| c.id())
        };
        let (writer, name) = NamedPipeWriter::create(Box::new(running)).map_err(|e| format!("cannot create the video pipe: {e}"))?;
        if let Some(a) = args.iter_mut().find(|a| *a == FD3) {
            *a = name;
        }
        feed = Some((writer, watch));
    }
    // a dshow device that carries its own sound needs no pipe
    let with_audio = with_audio && !matches!(s.source, CaptureSource::Device { audio: Some(_), .. });
    let mut cmd = command(program);
    cmd.args(["-hide_banner", "-nostats", "-progress", "pipe:2"]).args(args).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped());
    // the read end becomes fd 3 of the child (through the spawner thread of `spawn_tied`, which moves the Command)
    #[cfg(unix)]
    let mut fd3 = match video_in {
        Some(_) => Some(attach_fd3(&mut cmd).map_err(|e| format!("cannot create the video pipe: {e}"))?),
        None => None,
    };
    let spawned = cmd.spawn_tied();
    #[cfg(unix)]
    if let Some(p) = fd3.as_mut() {
        p.close_read_end(); // only ffmpeg reads now: its exit turns our writes into EPIPE instead of a stall
    }
    let mut child = spawned.map_err(spawn_err)?;

    assign_to_kill_on_close_job(&child);

    let stdin = Arc::new(Mutex::new(child.stdin.take()));
    let stderr_tail = Arc::new(Mutex::new(VecDeque::with_capacity(5)));
    // ffmpeg starts each input at t=0 by itself: audio t=0 is our first byte, video t=0 is ddagrab's first frame, which
    // comes ~0.3 s later (input/encoder init). Without a gate that is a constant 0.3 s lag of sound behind picture.
    // ffmpeg prints "Stream mapping:" right before it starts pulling frames, so audio is dropped until then.
    let gate = Arc::new(OnceLock::new());
    let video_open = Arc::new(OnceLock::new());
    let dropped = Arc::new(AtomicBool::new(false));
    let lagged = Arc::new(AtomicBool::new(false));
    let cuts = Arc::new(Cuts::default());
    let stderr_thread = child.stderr.take().map(|e| {
        let (lagged, cuts) = (lagged.clone(), cuts.clone());
        let (tail, gate, dropped) = (stderr_tail.clone(), gate.clone(), dropped.clone());
        let video_open = video_open.clone();
        std::thread::spawn(move || {
            let mut r = BufReader::new(e);
            let mut buf = Vec::new();
            let mut health = Health::default();
            while matches!(r.read_until(b'\n', &mut buf), Ok(n) if n > 0) {
                let line = String::from_utf8_lossy(&buf).trim_end().to_string();
                buf.clear();
                if line.is_empty() {
                    continue;
                }
                if is_progress_line(&line) {
                    // after a pause ffmpeg's `speed` (file time over wall time) says nothing
                    if health.line(&line) && !cuts.any() {
                        lagged.store(true, Ordering::SeqCst);
                    }
                    continue;
                }
                if is_dropped_line(&line) {
                    dropped.store(true, Ordering::SeqCst);
                }
                if line.starts_with("Input #0") {
                    let _ = video_open.set(Instant::now());
                }
                if line.starts_with("Stream mapping:") {
                    let _ = gate.set(Instant::now());
                }
                if let Ok(mut t) = tail.lock() {
                    if t.len() == 5 {
                        t.pop_front();
                    }
                    t.push_back(line);
                }
            }
        })
    });

    let audio = if with_audio {
        let (pipe, started, cuts) = (stdin.clone(), gate.clone(), cuts.clone());
        let (spawned, sound_only) = (Instant::now(), s.source == CaptureSource::AudioOnly);
        let sink = Box::new(move |samples: &[f32]| {
            if !sound_only && !sound_may_flow(&started, &video_open, spawned) {
                return;
            }
            write_samples(&pipe, &cuts, samples);
        });
        match AudioPipeline::start(s.audio, s.loopback_pid, s.mic.as_ref().map(|m| m.id.as_str()), sink) {
            Ok(p) => Some(p),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
        }
    } else {
        None
    };

    let info = with_note(start_info(s, enc), audio.as_ref().and_then(AudioPipeline::note));
    let child = Arc::new(Mutex::new(child));
    #[cfg(unix)]
    let writer = fd3.map(|p| p.writer);
    #[cfg(windows)]
    let writer = feed.map(|(writer, watch)| {
        let _ = watch.set(Arc::downgrade(&child));
        writer
    });
    #[cfg(not(any(unix, windows)))]
    let writer = None;
    Ok((FfmpegRecorder { child, stdin, audio, stderr_tail, stderr_thread, gate, dropped, lagged, info, cuts }, writer))
}

/// `concat -c copy` of the listed parts into `out` (runs on the stop worker; bounded like a stop).
pub fn concat(list: &Path, out: &Path, bytes: u64) -> Result<(), String> {
    let child = command(ffmpeg_program())
        .args(super::segments::concat_args(list, out))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn_tied()
        .map_err(spawn_err)?;
    assign_to_kill_on_close_job(&child);
    let child = Arc::new(Mutex::new(child));
    let err = child.lock().ok().and_then(|mut c| c.stderr.take());
    let tail = std::thread::spawn(move || {
        // the last line plus the first error line (bounded: one line each)
        let (mut last, mut first_err) = (String::new(), None);
        if let Some(e) = err {
            for l in BufReader::new(e).lines().map_while(Result::ok) {
                if first_err.is_none() {
                    first_err = super::segments::stderr_error(std::slice::from_ref(&l));
                }
                last = l;
            }
        }
        (last, first_err)
    });
    let status = finish(&child, super::segments::concat_timeout(bytes), || {})?;
    let (last, first_err) = tail.join().unwrap_or_default();
    match (status.success(), first_err) {
        (true, None) => Ok(()),
        (true, Some(e)) => Err(e),
        (false, _) => Err(format!("ffmpeg exited with {status}: {last}")),
    }
}

pub(crate) const AUDIO_GATE_FALLBACK: Duration = Duration::from_secs(5);
/// How long after the video input is open "Stream mapping:" may take before sound is sent anyway. ffmpeg 8.0 (Ubuntu
/// 26.04) prints that line only once it has read the first sound, so waiting for it alone cost the first seconds.
const MAPPING_WAIT: Duration = Duration::from_millis(500);

/// Whether sound goes to ffmpeg yet. The last arm covers an ffmpeg whose lines read differently.
pub(crate) fn sound_may_flow(gate: &OnceLock<Instant>, video_open: &OnceLock<Instant>, spawned: Instant) -> bool {
    gate.get().is_some() || video_open.get().is_some_and(|t| t.elapsed() >= MAPPING_WAIT) || spawned.elapsed() >= AUDIO_GATE_FALLBACK
}
const STOP_TIMEOUT: Duration = Duration::from_secs(10);

/// Runs `steps` (which may block on a wedged child, e.g. a full stdin pipe) then waits for exit.
/// A watchdog kills the child if the whole thing exceeds `timeout`, which unblocks `steps`.
fn finish(child: &Arc<Mutex<Child>>, timeout: Duration, steps: impl FnOnce()) -> Result<ExitStatus, String> {
    let killed = Arc::new(AtomicBool::new(false));
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let dog = {
        let (child, killed) = (child.clone(), killed.clone());
        std::thread::spawn(move || {
            if done_rx.recv_timeout(timeout) == Err(mpsc::RecvTimeoutError::Timeout) {
                killed.store(true, Ordering::SeqCst);
                if let Ok(mut c) = child.lock() {
                    let _ = c.kill();
                }
            }
        })
    };
    steps();
    let deadline = Instant::now() + timeout;
    let status = loop {
        let polled = child.lock().map_err(|_| "ffmpeg handle poisoned".to_string())?.try_wait();
        match polled.map_err(|e| format!("waiting for ffmpeg: {e}"))? {
            Some(st) => break st,
            None if Instant::now() >= deadline => {
                if let Ok(mut c) = child.lock() {
                    let _ = c.kill();
                    let _ = c.wait();
                }
                killed.store(true, Ordering::SeqCst);
                break ExitStatus::default();
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    };
    drop(done_tx);
    let _ = dog.join();
    if killed.load(Ordering::SeqCst) {
        return Err("ffmpeg did not exit; killed".into());
    }
    Ok(status)
}

impl Recorder for FfmpegRecorder {
    fn alive(&self) -> bool {
        child_alive(&self.child)
    }

    fn info(&self) -> String {
        self.info.clone()
    }

    fn dropped_flag(&self) -> Option<Arc<AtomicBool>> {
        Some(self.dropped.clone())
    }

    fn lag_flag(&self) -> Option<Arc<AtomicBool>> {
        Some(self.lagged.clone())
    }

    fn stop(self: Box<Self>) -> Result<(), String> {
        self.stop_after(|| {})
    }
}

impl FfmpegRecorder {
    /// `stop`, with `before` run under the same kill watchdog: a writer that feeds ffmpeg is joined there, so that an
    /// ffmpeg that no longer reads is killed (which frees the writer) instead of hanging Stop.
    #[allow(clippy::boxed_local)] // callers hand over the Box they got from `start`
    pub(crate) fn stop_after(mut self: Box<Self>, before: impl FnOnce()) -> Result<(), String> {
        let had_audio = self.audio.is_some();
        let audio = self.audio.take();
        let stdin = self.stdin.clone();
        let status = finish(&self.child, STOP_TIMEOUT, move || {
            before();
            if let Some(a) = audio {
                a.stop();
            }
            if let Ok(mut g) = stdin.lock() {
                if let (false, Some(w)) = (had_audio, g.as_mut()) {
                    let _ = w.write_all(b"q");
                }
                *g = None;
            }
        })?;
        if let Some(t) = self.stderr_thread.take() {
            let _ = t.join();
        }
        if status.success() {
            return Ok(());
        }
        let tail = self.stderr_tail.lock().map(|t| t.iter().cloned().collect::<Vec<_>>().join("\n")).unwrap_or_default();
        Err(format!("ffmpeg exited with {status}: {tail}"))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    #[cfg(windows)]
    use std::os::windows::io::AsRawHandle;

    #[test]
    fn dropped_line_detection() {
        assert!(is_dropped_line("[dshow @ 0x1] real-time buffer [Cam] [video input] too full or near too full (80% of size: 512000000 [rtbufsize parameter])! frame dropped!"));
        assert!(!is_dropped_line("frame=  10 fps=30"));
    }
    use crate::settings::Settings;

    #[test]
    fn a_gpu_without_d3d11_capture_records_through_gdi_and_says_so() {
        use super::super::ffmpeg_args::Gdi;
        let monitor = |h: u64| (h == 7).then_some((1920, -200, 2560, 1440));
        let pick = |source: CaptureSource, works: bool| {
            let mut s = Settings { source, ..Settings::default() };
            let note = capture_fallback(&mut s, &|| works, Some((1920, 1080)), &monitor);
            (s.gdi, note)
        };
        let area = CaptureSource::Area { hmonitor: 7, crop: [10, 20, 30, 41] };
        assert_eq!(pick(CaptureSource::Fullscreen, false), (Some(Gdi::Desktop(Some((0, 0, 1920, 1080)))), Some(GDI_CAPTURE)));
        assert_eq!(pick(area.clone(), false), (Some(Gdi::Desktop(Some((1930, -180, 2520, 1378)))), Some(GDI_CAPTURE)));
        // GDI reads a window's own surface, which lacks what DirectComposition draws (title bar, menus): say so
        assert_eq!(pick(CaptureSource::Window { hwnd: 42 }, false), (Some(Gdi::Window(42)), Some(GDI_WINDOW_CAPTURE)));
        assert_eq!(pick(CaptureSource::Fullscreen, true), (None, None));
        assert_eq!(pick(area, true), (None, None));
        let mut s = Settings { source: CaptureSource::AudioOnly, ..Settings::default() };
        assert_eq!(capture_fallback(&mut s, &|| panic!("nothing to capture"), None, &monitor), None);

        let argv = |gdi, enc| {
            let s = Settings { gdi: Some(gdi), audio: crate::settings::AudioSource::None, fps: 30, ..Settings::default() };
            super::super::ffmpeg_args::build_args(&s, enc, false, Path::new("o.mp4"), &InputCaps::default()).unwrap().join(" ")
        };
        let a = argv(Gdi::Desktop(Some((1930, -180, 2520, 1378))), Encoder::Software);
        assert!(a.starts_with("-y -f gdigrab -framerate 30 -offset_x 1930 -offset_y -180 -video_size 2520x1378 -i desktop -map 0:v -vf crop=trunc(iw/2)*2:trunc(ih/2)*2 -c:v "), "{a}");
        let a = argv(Gdi::Window(42), Encoder::Nvenc);
        assert!(a.starts_with("-y -f gdigrab -framerate 30 -i hwnd=42 -map 0:v -vf crop="), "{a}");
        assert!(!a.contains("ddagrab") && !a.contains("hwdownload"), "{a}");
    }

    #[test]
    fn missing_ffmpeg_is_clear_error() {
        // off Windows the screen sources have no capture backend yet (L1.1), which would fail before the spawn
        #[cfg(windows)]
        let s = Settings::default();
        #[cfg(not(windows))]
        let s = Settings { source: CaptureSource::AudioOnly, audio: crate::settings::AudioSource::Mic, ..Settings::default() };
        let r = start_with("ffmpeg-does-not-exist", Encoder::Software, &s, Path::new("x.mp4"));
        assert!(matches!(r, Err(e) if e.contains("ffmpeg not found on PATH")));
    }

    /// A program standing in for ffmpeg: a batch file on Windows (`win` is its script), a `sh` script elsewhere (`unix`).
    pub(crate) fn fake_program(tag: &str, win: &str, unix: &str) -> String {
        let d = std::env::temp_dir().join(format!("rs-forced-probe-{}-{tag}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        #[cfg(windows)]
        let (prog, body) = (d.join("ffmpeg.bat"), format!("@echo off\r\n{win}\r\n"));
        #[cfg(not(windows))]
        let (prog, body) = (d.join("ffmpeg.sh"), format!("#!/bin/sh\n{unix}\n"));
        #[cfg(windows)]
        let _ = unix;
        #[cfg(not(windows))]
        let _ = win;
        #[cfg(windows)]
        std::fs::write(&prog, body).unwrap();
        // Unix: a short-lived `sh` writes and chmods the script. Written from here, the write fd would be inherited by
        // any thread forking meanwhile (until its exec), and starting the script would fail with ETXTBSY.
        #[cfg(unix)]
        {
            let st = Command::new("sh")
                .args(["-c", "printf '%s' \"$1\" > \"$2\" && chmod 755 \"$2\"", "sh"])
                .arg(&body)
                .arg(&prog)
                .status()
                .unwrap();
            assert!(st.success(), "cannot write the fake program");
        }
        prog.to_string_lossy().into_owned()
    }

    /// The raw video pipe on fd 3 through the real spawn path, with a `sh` script as ffmpeg: every byte written arrives on
    /// fd 3, dropping the writer ends the input, and the stderr reader (the "Stream mapping:" gate for the audio pipe) and
    /// the stop path behave as for any other source.
    #[cfg(unix)]
    #[test]
    fn video_pipe_reaches_fd3_and_stop_keeps_the_stderr_gate() {
        let d = std::env::temp_dir().join(format!("rs-fd3-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let (count, argv) = (d.join("count"), d.join("argv"));
        let script = format!(
            "echo 'Stream mapping:' >&2; echo \"$@\" > '{}'; wc -c <&3 > '{}'; echo 'late line' >&2; exit $(cat '{}')",
            argv.display(),
            count.display(),
            d.join("code").display()
        );
        let s = Settings { audio: crate::settings::AudioSource::None, ..Settings::default() };
        let pipe_in = super::super::video_input::pipe::args();
        for (code, tag) in [("0", "ok"), ("3", "fail")] {
            std::fs::write(d.join("code"), code).unwrap();
            let prog = fake_program(&format!("fd3-{tag}"), "exit 0", &script);
            let (rec, mut w) = start_with_pipe(&prog, Encoder::Software, &s, Path::new("x.mp4"), pipe_in.clone()).unwrap();
            w.write_all(&vec![1u8; 100_000]).unwrap();
            drop(w);
            let r = Box::new(rec).stop();
            let got: usize = std::fs::read_to_string(&count).unwrap().trim().parse().unwrap();
            assert_eq!(got, 100_000, "every byte reaches fd 3");
            assert!(std::fs::read_to_string(&argv).unwrap().contains("-i pipe:3"));
            match (code, r) {
                ("0", r) => assert!(r.is_ok(), "{r:?}"),
                (_, Err(e)) => assert!(e.contains("Stream mapping:") && e.contains("late line"), "stderr tail reaches the error: {e}"),
                (_, Ok(())) => panic!("a failing ffmpeg must report"),
            }
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Forking threads inherit a half-written script's write fd until their own exec: a script written by this process
    /// then fails to start with ETXTBSY ("Text file busy"). Hammers that race; `fake_program` must never lose it.
    #[cfg(unix)]
    #[test]
    fn fake_program_never_hits_text_file_busy_while_other_threads_fork() {
        let stop = AtomicBool::new(false);
        std::thread::scope(|sc| {
            for _ in 0..4 {
                sc.spawn(|| {
                    while !stop.load(Ordering::Relaxed) {
                        let _ = Command::new("true").status();
                    }
                });
            }
            let failure = (0..150).find_map(|n| {
                let prog = fake_program(&format!("etxtbsy-{n}"), "", "exit 0");
                match Command::new(&prog).status() {
                    Ok(s) if s.success() => None,
                    r => Some(format!("run {n}: {r:?}")),
                }
            });
            stop.store(true, Ordering::Relaxed);
            assert_eq!(failure, None);
        });
    }

    /// A child that lives for 30 s: `ping` on Windows (no `sleep` there), `sleep` elsewhere.
    fn sleeper() -> Child {
        #[cfg(windows)]
        let mut c = command("ping");
        #[cfg(windows)]
        c.args(["-n", "30", "127.0.0.1"]);
        #[cfg(not(windows))]
        let mut c = command("sleep");
        #[cfg(not(windows))]
        c.arg("30");
        c.stdout(Stdio::null()).spawn().expect("spawn a long-lived child")
    }

    #[test]
    fn a_hanging_forced_probe_times_out_and_falls_back_with_the_notice() {
        let hang = fake_program("hang", "ping -n 6 127.0.0.1 >nul", "sleep 6");
        let s = Settings { encoder: crate::settings::EncoderPref::Nvenc, ..Settings::default() };
        let t = Instant::now();
        let r = pick_forced(&hang, &s, Duration::from_millis(200), &Mutex::new(Vec::new()));
        assert_eq!(r, Ok((Encoder::Software, Some(super::super::ENCODER_FALLBACK))));
        assert!(t.elapsed() < Duration::from_secs(4), "{:?}", t.elapsed());
    }

    #[test]
    fn forced_software_resolves_the_encoder_and_reports_a_missing_one_translated() {
        // every trial encode fails: the forced path must say so (NO_SOFTWARE_ENCODER), not hand ffmpeg an encoder it lacks
        let none = fake_program("no-software", "exit /b 1", "exit 1");
        let s = Settings { encoder: crate::settings::EncoderPref::Software, codec: Codec::Hevc, ..Settings::default() };
        assert_eq!(pick_forced(&none, &s, Duration::from_secs(5), &Mutex::new(Vec::new())), Err(NO_SOFTWARE_ENCODER.to_string()));
    }

    #[test]
    fn a_working_forced_probe_is_cached_so_the_second_start_does_not_probe() {
        let ok = fake_program("ok", "exit /b 0", "exit 0");
        let s = Settings { encoder: crate::settings::EncoderPref::Amf, ..Settings::default() };
        let cache = Mutex::new(Vec::new());
        assert_eq!(pick_forced(&ok, &s, Duration::from_secs(5), &cache), Ok((Encoder::Amf, None)));
        // a program that cannot even start would be an Err if the probe ran again
        assert_eq!(pick_forced("ffmpeg-does-not-exist", &s, Duration::from_secs(5), &cache), Ok((Encoder::Amf, None)));
    }

    #[test]
    fn a_forced_probe_that_cannot_start_ffmpeg_reports_the_same_error_as_auto() {
        let s = Settings { encoder: crate::settings::EncoderPref::Nvenc, ..Settings::default() };
        assert_eq!(pick_forced("ffmpeg-does-not-exist", &s, Duration::from_secs(5), &Mutex::new(Vec::new())), Err(NOT_FOUND.to_string()));
    }

    #[test]
    fn probe_uses_testsrc2_not_ddagrab() {
        for enc in [Encoder::Nvenc, Encoder::Amf, Encoder::Software] {
            let a = probe_args(Codec::Hevc, enc).join(" ");
            // Windows and the software candidates keep the one-frame trial; elsewhere hardware trials a realistic size
            if enc == Encoder::Software || cfg!(windows) {
                assert!(a.contains("-f lavfi -i testsrc2=size=256x256:rate=1 -frames:v 1 -c:v "), "{a}");
            } else {
                assert!(a.contains("-f lavfi -i testsrc2=size=1920x1080:rate=30 -frames:v 60 -c:v "), "{a}");
            }
            assert!(a.ends_with("-f null -") && !a.contains("ddagrab") && !a.contains("hwdownload"), "{a}");
        }
    }

    #[test]
    fn the_hardware_trial_is_a_recording_in_miniature() {
        let a = hardware_trial_args("h264_nvenc", None).join(" ");
        assert!(a.contains("-c:v h264_nvenc -bf 0 -delay 0 -f null -"), "{a}");
        let v = hardware_trial_args("hevc_vaapi", Some(Path::new("/dev/dri/renderD129"))).join(" ");
        assert!(v.starts_with("-hide_banner -vaapi_device /dev/dri/renderD129 -f lavfi -i testsrc2=size=1920x1080:rate=30 -frames:v 60 -vf format=nv12,hwupload -c:v hevc_vaapi -bf 0 -f null -"), "{v}");
        assert!(!v.contains("-delay"), "{v}");
    }

    #[test]
    fn the_trial_budget_is_realtime_plus_startup_and_never_beyond_the_deadline() {
        // 60 frames at 30 fps = 2 s of content, plus 2.5 s of start-up: an encoder at 0.034x (the NVENC stall) is far over
        assert_eq!(trial_budget(Duration::from_secs(20)), Duration::from_millis(4500));
        assert_eq!(trial_budget(Duration::from_millis(200)), Duration::from_millis(200));
    }

    fn nodes() -> Vec<PathBuf> {
        ["/dev/dri/renderD128", "/dev/dri/renderD129"].map(PathBuf::from).to_vec()
    }

    // two GPUs: the Intel iGPU is renderD128 and the NVIDIA card renderD129 (which has no VA-API driver)
    #[test]
    fn probe_skips_failing_node_and_uses_next() {
        let cache = Mutex::new(Vec::new());
        let tried = Mutex::new(Vec::new());
        // renderD128 fails (say, the first node is the card without a VA-API driver), renderD129 works
        let r = vaapi_node_with(&cache, Codec::H264, &nodes(), &|n| {
            tried.lock().unwrap().push(n.to_path_buf());
            Ok(n.ends_with("renderD129"))
        });
        assert_eq!(r, Ok(Some(PathBuf::from("/dev/dri/renderD129"))));
        assert_eq!(tried.lock().unwrap().len(), 2, "a failing node does not abort the probe");
        // the answer is cached: no node is tried again
        assert_eq!(vaapi_node_with(&cache, Codec::H264, &nodes(), &|_| panic!("cached")), Ok(Some(PathBuf::from("/dev/dri/renderD129"))));
        // the other codec is its own question
        let hevc = vaapi_node_with(&cache, Codec::Hevc, &nodes(), &|n| Ok(n.ends_with("renderD128")));
        assert_eq!(hevc, Ok(Some(PathBuf::from("/dev/dri/renderD128"))));
        // this machine: renderD128 works, so renderD129 is never tried
        let fresh = Mutex::new(Vec::new());
        let seen = Mutex::new(Vec::new());
        let r = vaapi_node_with(&fresh, Codec::H264, &nodes(), &|n| {
            seen.lock().unwrap().push(n.to_path_buf());
            Ok(n.ends_with("renderD128"))
        });
        assert_eq!((r, seen.lock().unwrap().len()), (Ok(Some(PathBuf::from("/dev/dri/renderD128"))), 1));
    }

    #[test]
    fn no_working_node_is_not_an_error_but_a_spawn_failure_is() {
        let c = Mutex::new(Vec::new());
        assert_eq!(vaapi_node_with(&c, Codec::H264, &nodes(), &|_| Ok(false)), Ok(None));
        assert_eq!(vaapi_node_with(&c, Codec::H264, &[], &|_| panic!("no nodes, no trial")), Ok(None));
        assert_eq!(vaapi_node_with(&c, Codec::H264, &nodes(), &|_| Err(NOT_FOUND.into())), Err(NOT_FOUND.to_string()));
        assert!(cached_vaapi(&c, Codec::H264).is_none(), "failures are not cached");
    }

    #[cfg(unix)]
    #[test]
    fn a_trial_slower_than_realtime_is_rejected() {
        // a "ffmpeg" that takes 6 s per trial: far beyond the 2 s of content plus start-up
        let slow = fake_program("slow-hw", "ping -n 7 127.0.0.1 >nul", "sleep 6");
        let t = Instant::now();
        let r = probe_one_with(&slow, Codec::H264, Encoder::Nvenc, Duration::from_secs(20));
        assert_eq!(r, Ok(false));
        assert!(t.elapsed() < Duration::from_millis(5800), "killed at the 4.5 s budget, not run to the 20 s deadline: {:?}", t.elapsed());
    }

    #[cfg(windows)]
    #[test]
    fn gfxcapture_probe_parses_help_text() {
        assert!(has_gfxcapture("Filter gfxcapture
  Capture graphics.
"));
        assert!(!has_gfxcapture("Unknown filter 'gfxcapture'.
"));
    }

    /// A game recording keeps normal priority: below normal can starve the capture and mux threads when the game
    /// saturates the CPU (dropped frames, stalled audio). The game's share is protected by the fastest encoder preset.
    #[cfg(windows)]
    #[test]
    fn game_child_keeps_normal_priority() {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetPriorityClass(process: *mut std::ffi::c_void) -> u32;
        }
        let default = crate::editor::cmd::default_child_priority();
        let mut c = sleeper();
        let got = unsafe { GetPriorityClass(c.as_raw_handle()) };
        let _ = c.kill();
        let _ = c.wait();
        assert_eq!(got, default, "the parent's default priority, no lowering flag");
    }

    #[test]
    fn sound_waits_for_the_mapping_line_only_briefly_once_the_video_input_is_open() {
        let (gate, video_open) = (OnceLock::new(), OnceLock::new());
        let now = Instant::now();
        assert!(!sound_may_flow(&gate, &video_open, now));
        video_open.set(now).unwrap();
        assert!(!sound_may_flow(&gate, &video_open, now), "ffmpeg 7 and 9 map at once: sound still waits for it");
        std::thread::sleep(MAPPING_WAIT);
        assert!(sound_may_flow(&gate, &video_open, now), "ffmpeg 8.0 waits for sound");
        gate.set(now).unwrap();
        assert!(sound_may_flow(&gate, &OnceLock::new(), now));
    }

    #[test]
    fn child_alive_flips_when_process_exits() {
        let child = sleeper();
        let child = Arc::new(Mutex::new(child));
        assert!(child_alive(&child));
        child.lock().expect("lock").kill().expect("kill");
        let t = Instant::now();
        while child_alive(&child) {
            assert!(t.elapsed() < Duration::from_secs(2), "still alive after kill");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn probe_caches_hardware_but_reprobes_software_and_errors() {
        let cell = OnceLock::new();
        // Transient failure: hardware probes fail, software works -> Software, not cached.
        let r = probe_cached(&cell, "hevc", |e| Ok(e == Encoder::Software));
        assert_eq!(r, Ok(Encoder::Software));
        assert!(cell.get().is_none());
        // Error is not cached either.
        let r = probe_cached(&cell, "hevc", |_| Err("boom".to_string()));
        assert_eq!(r, Err("boom".to_string()));
        assert!(cell.get().is_none());
        // Hardware works now -> cached; later probes never run. "Hardware" is the first Auto encoder of this OS.
        let hw = crate::engine::encoder_order(crate::settings::EncoderPref::Auto)[0];
        assert_eq!(probe_cached(&cell, "hevc", |e| Ok(e == hw)), Ok(hw));
        assert_eq!(probe_cached(&cell, "hevc", |_| panic!("must use cache")), Ok(hw));
    }

    #[test]
    fn an_audio_only_recording_names_no_video_encoder() {
        let audio = Settings { source: CaptureSource::AudioOnly, ..Settings::default() };
        assert_eq!(start_info(&audio, Encoder::Software), "ffmpeg · aac");
        assert!(start_info(&Settings::default(), Encoder::Software).contains("fps"));
    }

    #[test]
    fn info_names_encoder_and_warns_for_software() {
        assert_eq!(info_text(Codec::Hevc, Encoder::Nvenc, 60), "ffmpeg · hevc_nvenc · 60 fps");
        assert_eq!(info_text(Codec::H264, Encoder::Vaapi, 30), "ffmpeg · h264_vaapi · 30 fps · renderD128", "the node that encodes is named");
        let sw = info_text(Codec::H264, Encoder::Software, 30);
        assert!(sw.contains("libx264") && sw.contains("software encoder — may drop frames at 4K"), "{sw}");
    }

    #[test]
    fn software_encoder_prefers_x264_falls_back_and_caches_successes_only() {
        let cache = SoftwareCache::new(Vec::new());
        let tried = Mutex::new(Vec::new());
        let only_openh264 = |n: &str| -> Result<bool, String> {
            if let Ok(mut t) = tried.lock() {
                t.push(n.to_string());
            }
            Ok(n == "libopenh264")
        };
        // libx264 missing: libopenh264 is found after libx264 was tried
        assert_eq!(software_encoder_with(&cache, Codec::H264, &only_openh264), Ok("libopenh264"));
        assert_eq!(tried.lock().map(|t| t.clone()).unwrap_or_default(), ["libx264", "libopenh264"]);
        // cached: no further trial run
        assert_eq!(software_encoder_with(&cache, Codec::H264, &|_| panic!("cached")), Ok("libopenh264"));
        // HEVC without libx265: the clear reason, and nothing cached
        assert_eq!(software_encoder_with(&cache, Codec::Hevc, &|_| Ok(false)), Err(NO_SOFTWARE_ENCODER.to_string()));
        // a spawn failure is reported as such and not cached; the next start tries again
        assert_eq!(software_encoder_with(&cache, Codec::Hevc, &|_| Err("ffmpeg missing".into())), Err("ffmpeg missing".to_string()));
        assert_eq!(software_encoder_with(&cache, Codec::Hevc, &|n| Ok(n == "libx265")), Ok("libx265"));
    }

    #[test]
    fn wedged_child_is_killed_even_if_steps_block() {
        let child = sleeper();
        let child = Arc::new(Mutex::new(child));
        let c2 = child.clone();
        let t = Instant::now();
        // Simulates AudioPipeline::stop blocked on a full stdin pipe until the child dies.
        let r = finish(&child, Duration::from_millis(300), move || loop {
            match c2.lock() {
                Ok(mut c) => match c.try_wait() {
                    Ok(Some(_)) => break,
                    _ => {}
                },
                _ => {}
            }
            std::thread::sleep(Duration::from_millis(20));
        });
        assert_eq!(r.err().as_deref(), Some("ffmpeg did not exit; killed"));
        assert!(t.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn default_codec_becomes_h264_only_when_hevc_has_no_gpu_and_was_never_chosen() {
        let sw = |_: &Settings| Ok((Encoder::Software, None));
        let auto = Settings { encoder: crate::settings::EncoderPref::Auto, ..Settings::default() };
        let (s, _, note) = resolve_with(&auto, &sw).unwrap();
        assert_eq!((s.codec, note), (Codec::H264, Some(SOFTWARE_H264)));
        let chosen = Settings { codec_auto: false, ..auto.clone() };
        assert_eq!(resolve_with(&chosen, &sw).unwrap().0.codec, Codec::Hevc);
        let gpu = |_: &Settings| Ok((Encoder::Nvenc, None));
        assert_eq!(resolve_with(&auto, &gpu).unwrap().0.codec, Codec::Hevc);
        // no libx265 at all
        let no_hevc = |s: &Settings| if s.codec == Codec::Hevc { Err(NO_SOFTWARE_ENCODER.to_string()) } else { Ok((Encoder::Software, None)) };
        assert_eq!(resolve_with(&auto, &no_hevc).unwrap().0.codec, Codec::H264);
    }

    #[test]
    fn av1_recording_is_gpu_only() {
        let av1 = Settings { codec: Codec::Av1, codec_auto: false, ..Settings::default() };
        let gpu = |_: &Settings| Ok((Encoder::Qsv, None));
        assert_eq!(resolve_with(&av1, &gpu).unwrap().0.codec, Codec::Av1);
        let none = |s: &Settings| Ok((if s.codec == Codec::Hevc { Encoder::Nvenc } else { Encoder::Software }, None));
        let (s, e, note) = resolve_with(&av1, &none).unwrap();
        assert_eq!((s.codec, e, note), (Codec::Hevc, Encoder::Nvenc, Some(AV1_UNAVAILABLE)));
        let sw = |_: &Settings| Ok((Encoder::Software, None));
        assert_eq!(resolve_with(&av1, &sw).unwrap().0.codec, Codec::H264);
    }

    #[test]
    fn software_fallback_records_30_fps_unless_the_user_chose() {
        let mut s = Settings::default();
        assert_eq!(tune_software(&mut s, Encoder::Software), Some(SOFTWARE_30_FPS));
        assert_eq!(s.fps, 30);
        let mut s = Settings { fps_auto: false, ..Settings::default() };
        assert_eq!((tune_software(&mut s, Encoder::Software), s.fps), (None, 60));
        let mut s = Settings::default();
        assert_eq!((tune_software(&mut s, Encoder::Nvenc), s.fps), (None, 60));
    }

    #[test]
    fn a_skipped_hardware_encoder_is_told() {
        use Encoder::*;
        // (chosen, an NVIDIA driver is installed, a GPU that could encode is there)
        assert_eq!(fallback_note(Nvenc, true, true), None);
        assert_eq!(fallback_note(Vaapi, true, true), Some(NVENC_FAILED));
        assert_eq!(fallback_note(Software, true, true), Some(NVENC_FAILED));
        assert_eq!(fallback_note(Software, false, true), Some(HARDWARE_FAILED));
        assert_eq!(fallback_note(Software, false, false), None, "no GPU: nothing failed");
        assert_eq!(fallback_note(Vaapi, false, true), None, "no NVIDIA card: VA-API is the normal choice");
    }

    #[test]
    fn a_rate_the_encoder_cannot_hold_steps_down_fps_then_size() {
        let fit = |auto, size, ok: &dyn Fn((u32, u32), u32) -> bool| {
            let mut s = Settings { fps_auto: auto, ..Settings::default() };
            let note = fit_rate_with(&mut s, size, true, ok);
            (s.fps, s.scale_to, note)
        };
        let uhd = (3840, 2160);
        assert_eq!(fit(true, uhd, &|_, _| true), (60, None, None));
        assert_eq!(fit(true, uhd, &|_, f| f <= 30), (30, None, Some(REDUCED_FPS)));
        assert_eq!(fit(true, uhd, &|(_, h), f| h <= 1080 && f <= 30), (30, Some((1920, 1080)), Some(REDUCED_SIZE)));
        assert_eq!(fit(false, uhd, &|(_, h), _| h <= 1080), (60, Some((1920, 1080)), Some(REDUCED_SIZE)), "a chosen fps stays");
        assert_eq!(fit(false, uhd, &|_, _| false), (60, None, Some(MAY_DROP)), "nothing passes: change nothing, warn");
        assert_eq!(fit(true, uhd, &|_, _| false), (30, Some((1920, 1080)), Some(REDUCED_SIZE)), "1080p30 needs no test");
        assert_eq!(fit(true, (2560, 1440), &|_, _| false).2, Some(REDUCED_SIZE));
        assert_eq!(fit(true, (1920, 1080), &|_, f| f <= 30), (30, None, Some(REDUCED_FPS)));
        let mut s = Settings { fps: 30, ..Settings::default() };
        assert_eq!(fit_rate_with(&mut s, (1920, 1080), true, &|_, _| panic!("1080p30 is what the encoder probe already proved")), None);
    }

    #[test]
    fn a_wide_screen_keeps_its_aspect_when_scaled() {
        assert_eq!(fit_1080((5120, 1440)), (1920, 540));
        assert_eq!(fit_1080((2560, 1600)), (1728, 1080));
        assert_eq!(fit_1080((1280, 720)), (1280, 720));
    }

    #[test]
    fn the_trial_rate_leaves_the_start_up_out() {
        let at = |ms| Duration::from_millis(ms);
        assert_eq!(sustained_fps(&[(at(900), 0), (at(1000), 10), (at(2000), 70)]), Some(60.0));
        assert_eq!(sustained_fps(&[(at(900), 30), (at(1000), 120)]), None, "too short to say");
    }

    #[test]
    fn a_recording_that_falls_behind_is_noticed_from_the_progress_lines() {
        let feed = |lines: &[&str]| {
            let mut h = Health::default();
            lines.iter().fold(false, |lag, l| h.line(l) || lag)
        };
        assert!(!feed(&["out_time_us=4000000", "speed=0.5x"]), "the start is not judged");
        assert!(!feed(&["out_time_us=20000000", "speed=0.98x"]));
        assert!(feed(&["out_time_us=20000000", "speed=0.71x"]));
        assert!(feed(&["frame=600", "drop_frames=90"]));
        assert!(!feed(&["frame=600", "drop_frames=3"]));
        assert!(is_progress_line("speed=   1x") && is_progress_line("stream_0_0_q=28.0") && !is_progress_line("Error: x=1"));
    }
}
