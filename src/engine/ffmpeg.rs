use super::ffmpeg_args::{build_args, encoder_name, Encoder};
use super::Recorder;
use crate::audio::capture::AudioPipeline;
use crate::settings::{AudioSource, Codec, Settings};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const NOT_FOUND: &str = "ffmpeg not found on PATH";

fn command(program: &str) -> Command {
    let mut c = Command::new(program);
    c.creation_flags(CREATE_NO_WINDOW);
    c
}

fn spawn_err(e: std::io::Error) -> String {
    if e.kind() == ErrorKind::NotFound {
        NOT_FOUND.into()
    } else {
        format!("failed to start ffmpeg: {e}")
    }
}

fn probe_one(codec: Codec, enc: Encoder) -> Result<bool, String> {
    let mut c = command("ffmpeg");
    c.args(["-hide_banner", "-f", "lavfi", "-i", "ddagrab=output_idx=0:framerate=1", "-frames:v", "1"]);
    if enc == Encoder::Software {
        c.args(["-vf", "hwdownload,format=bgra"]);
    }
    c.args(["-c:v", encoder_name(codec, enc), "-f", "null", "-"]);
    let status = c
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(spawn_err)?;
    Ok(status.success())
}

pub fn probe_encoder(codec: Codec) -> Result<Encoder, String> {
    static HEVC: OnceLock<Result<Encoder, String>> = OnceLock::new();
    static H264: OnceLock<Result<Encoder, String>> = OnceLock::new();
    let cell = match codec {
        Codec::Hevc => &HEVC,
        Codec::H264 => &H264,
    };
    cell.get_or_init(|| {
        for enc in [Encoder::Nvenc, Encoder::Amf, Encoder::Software] {
            if probe_one(codec, enc)? {
                return Ok(enc);
            }
        }
        Err(format!("no working encoder for {}", if codec == Codec::Hevc { "hevc" } else { "h264" }))
    })
    .clone()
}

pub struct FfmpegRecorder {
    child: Arc<Mutex<Child>>,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    audio: Option<AudioPipeline>,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    stderr_thread: Option<JoinHandle<()>>,
}

pub fn start(s: &Settings, out: &Path) -> Result<FfmpegRecorder, String> {
    let enc = probe_encoder(s.codec)?;
    start_with("ffmpeg", enc, s, out)
}

pub fn start_with(program: &str, enc: Encoder, s: &Settings, out: &Path) -> Result<FfmpegRecorder, String> {
    let with_audio = s.audio != AudioSource::None;
    let mut child = command(program)
        .args(["-hide_banner", "-nostats"])
        .args(build_args(s, enc, with_audio, out))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(spawn_err)?;

    let stdin = Arc::new(Mutex::new(child.stdin.take()));
    let stderr_tail = Arc::new(Mutex::new(VecDeque::with_capacity(5)));
    let stderr_thread = child.stderr.take().map(|e| {
        let tail = stderr_tail.clone();
        std::thread::spawn(move || {
            let mut r = BufReader::new(e);
            let mut buf = Vec::new();
            while matches!(r.read_until(b'\n', &mut buf), Ok(n) if n > 0) {
                let line = String::from_utf8_lossy(&buf).trim_end().to_string();
                buf.clear();
                if line.is_empty() {
                    continue;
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
        let pipe = stdin.clone();
        let sink = Box::new(move |samples: &[f32]| {
            let bytes: Vec<u8> = samples.iter().flat_map(|f| f.to_le_bytes()).collect();
            if let Ok(mut g) = pipe.lock() {
                // ffmpeg died: drop silently, stop() reports its exit status.
                if g.as_mut().is_some_and(|w| w.write_all(&bytes).is_err()) {
                    *g = None;
                }
            }
        });
        match AudioPipeline::start(s.audio, sink) {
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

    Ok(FfmpegRecorder { child: Arc::new(Mutex::new(child)), stdin, audio, stderr_tail, stderr_thread })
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
    fn stop(mut self: Box<Self>) -> Result<(), String> {
        let had_audio = self.audio.is_some();
        let audio = self.audio.take();
        let stdin = self.stdin.clone();
        let status = finish(&self.child, STOP_TIMEOUT, move || {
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
mod tests {
    use super::*;
    use crate::settings::Settings;

    #[test]
    fn missing_ffmpeg_is_clear_error() {
        let r = start_with("ffmpeg-does-not-exist", Encoder::Software, &Settings::default(), Path::new("x.mp4"));
        assert!(matches!(r, Err(e) if e.contains("ffmpeg not found on PATH")));
    }

    #[test]
    fn wedged_child_is_killed_even_if_steps_block() {
        let child = command("ping").args(["-n", "30", "127.0.0.1"]).stdout(Stdio::null()).spawn().expect("spawn ping");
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
}
