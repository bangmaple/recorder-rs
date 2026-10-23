use super::ffmpeg_args::{build_args, encoder_name, Encoder};
use super::Recorder;
use crate::audio::capture::AudioPipeline;
use crate::settings::{AudioSource, Codec, Settings};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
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
    child: Child,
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

    Ok(FfmpegRecorder { child, stdin, audio, stderr_tail, stderr_thread })
}

impl Recorder for FfmpegRecorder {
    fn stop(mut self: Box<Self>) -> Result<(), String> {
        let had_audio = self.audio.is_some();
        if let Some(a) = self.audio.take() {
            a.stop();
        }
        if let Ok(mut g) = self.stdin.lock() {
            if let (false, Some(w)) = (had_audio, g.as_mut()) {
                let _ = w.write_all(b"q");
            }
            *g = None;
        }

        let deadline = Instant::now() + Duration::from_secs(10);
        let status = loop {
            match self.child.try_wait().map_err(|e| format!("waiting for ffmpeg: {e}"))? {
                Some(st) => break st,
                None if Instant::now() >= deadline => {
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                    return Err("ffmpeg did not exit; killed".into());
                }
                None => std::thread::sleep(Duration::from_millis(50)),
            }
        };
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
}
