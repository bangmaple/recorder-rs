use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use super::adjust::{filter_chain, Adjustments};
use super::cmd;
use crate::engine::ffmpeg::assign_to_kill_on_close_job;

/// A decoded, downscaled still of one source frame; `render` filters it without touching the source again.
#[derive(Clone, Debug)]
pub struct FrameCache {
    pub png: Vec<u8>,
    pub width: u32,
    pub source: PathBuf,
    pub time_s: f64,
}

/// Longest a preview ffmpeg may run before it is killed and the call fails with `preview timed out`.
pub const PREVIEW_TIMEOUT: Duration = Duration::from_secs(30);

/// Runs ffmpeg with `args`, feeding `stdin` (if any) from a thread. Returns stdout bytes, or the first stderr line on failure.
fn run_ffmpeg(args: &[&str], stdin: Option<&[u8]>) -> Result<Vec<u8>, String> {
    let all: Vec<&str> = ["-hide_banner", "-loglevel", "error"].into_iter().chain(args.iter().copied()).collect();
    run_program("ffmpeg", &all, stdin, PREVIEW_TIMEOUT)
}

/// Runs `program` with `args`; kills it and returns `preview timed out` once `timeout` has passed.
fn run_program(program: &str, args: &[&str], stdin: Option<&[u8]>, timeout: Duration) -> Result<Vec<u8>, String> {
    let mut child = cmd::command(program)
        .args(args)
        .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => format!("{program} not found on PATH"),
            _ => format!("cannot start {program}: {e}"),
        })?;
    assign_to_kill_on_close_job(&child);
    let (stdout, stderr, stdin_pipe) = (child.stdout.take(), child.stderr.take(), child.stdin.take());
    let (out, err, status) = std::thread::scope(|s| {
        if let (Some(mut pipe), Some(data)) = (stdin_pipe, stdin) {
            // A write error means the child closed stdin early (or was killed); its exit status and stderr report why.
            s.spawn(move || {
                let _ = pipe.write_all(data);
            });
        }
        let drain = |p: Option<Box<dyn Read + Send>>| {
            p.map(|mut p| {
                s.spawn(move || {
                    let mut buf = Vec::new();
                    let _ = p.read_to_end(&mut buf);
                    buf
                })
            })
        };
        let out_t = drain(stdout.map(|p| Box::new(p) as Box<dyn Read + Send>));
        let err_t = drain(stderr.map(|p| Box::new(p) as Box<dyn Read + Send>));
        let deadline = Instant::now() + timeout;
        let status = loop {
            match child.try_wait() {
                Ok(Some(st)) => break Ok(st),
                Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
                other => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err(match other {
                        Err(e) => format!("{program} wait failed: {e}"),
                        _ => "preview timed out".to_string(),
                    });
                }
            }
        };
        let join = |t: Option<std::thread::ScopedJoinHandle<'_, Vec<u8>>>| t.and_then(|h| h.join().ok()).unwrap_or_default();
        (join(out_t), join(err_t), status)
    });
    let status = status?;
    if status.success() {
        return Ok(out);
    }
    let text = String::from_utf8_lossy(&err);
    Err(text.lines().next().map_or_else(|| format!("{program} exited with {status}"), str::to_string))
}

/// Decodes the frame at `time_s` of `source`, scaled to `width` px wide, as PNG.
pub fn load_frame(source: &Path, time_s: f64, width: u32) -> Result<FrameCache, String> {
    let src = source.to_string_lossy();
    let (t, scale) = (format!("{time_s:.3}"), format!("scale={width}:-2"));
    let png = run_ffmpeg(
        &["-ss", &t, "-i", &src, "-vf", &scale, "-frames:v", "1", "-f", "image2pipe", "-c:v", "png", "pipe:1"],
        None,
    )?;
    if png.is_empty() {
        return Err(format!("no frame at {time_s} s"));
    }
    Ok(FrameCache { png, width, source: source.to_path_buf(), time_s })
}

/// Applies the adjustments to the cached frame; neutral adjustments return the cached PNG without spawning ffmpeg.
pub fn render(cache: &FrameCache, adj: &Adjustments) -> Result<Vec<u8>, String> {
    let Some(chain) = filter_chain(adj, cache.width, true) else {
        return Ok(cache.png.clone());
    };
    let png = run_ffmpeg(
        &["-f", "image2pipe", "-c:v", "png", "-i", "pipe:0", "-vf", &chain, "-frames:v", "1", "-f", "image2pipe", "-c:v", "png", "pipe:1"],
        Some(&cache.png),
    )?;
    if png.is_empty() {
        return Err("preview produced no image".to_string());
    }
    Ok(png)
}

/// Mean luma (0-255) of a PNG, via ffmpeg `signalstats`. Test/diagnostic helper.
pub fn mean_luma(png: &[u8]) -> Result<f64, String> {
    let out = run_ffmpeg(
        &["-f", "image2pipe", "-c:v", "png", "-i", "pipe:0", "-vf", "signalstats,metadata=print:file=-", "-f", "null", "-"],
        Some(png),
    )?;
    String::from_utf8_lossy(&out)
        .lines()
        .find_map(|l| l.split_once("lavfi.signalstats.YAVG=").and_then(|(_, v)| v.trim().parse().ok()))
        .ok_or_else(|| "no YAVG in signalstats output".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A command that runs far longer than the test timeout, without needing ffmpeg.
    fn long_running() -> (&'static str, Vec<&'static str>) {
        if cfg!(windows) {
            ("ping", vec!["-n", "30", "127.0.0.1"])
        } else {
            ("sleep", vec!["30"])
        }
    }

    #[test]
    fn deadline_kills_a_stuck_child() {
        let (prog, args) = long_running();
        let t = Instant::now();
        let r = run_program(prog, &args, None, Duration::from_millis(300));
        assert_eq!(r, Err("preview timed out".to_string()));
        assert!(t.elapsed() < Duration::from_secs(5), "took {:?}", t.elapsed());
    }

    #[test]
    fn finished_child_beats_the_deadline() {
        let (prog, args) = if cfg!(windows) { ("cmd", vec!["/C", "echo hi"]) } else { ("echo", vec!["hi"]) };
        let out = run_program(prog, &args, None, PREVIEW_TIMEOUT).unwrap_or_default();
        assert!(String::from_utf8_lossy(&out).starts_with("hi"), "{out:?}");
    }

    #[test]
    fn default_timeout_is_30_seconds() {
        assert_eq!(PREVIEW_TIMEOUT, Duration::from_secs(30));
    }

    #[test]
    fn neutral_render_returns_cache_without_spawning() {
        let cache = FrameCache { png: vec![1, 2, 3, 4, 5], width: 960, source: PathBuf::from("nope.mp4"), time_s: 1.0 };
        assert_eq!(render(&cache, &Adjustments::default()), Ok(vec![1, 2, 3, 4, 5]));
    }
}
