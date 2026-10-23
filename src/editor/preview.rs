use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use super::adjust::{filter_chain, Adjustments};
use super::cmd;

/// A decoded, downscaled still of one source frame; `render` filters it without touching the source again.
#[derive(Clone, Debug)]
pub struct FrameCache {
    pub png: Vec<u8>,
    pub width: u32,
    pub source: PathBuf,
    pub time_s: f64,
}

/// Runs ffmpeg with `args`, feeding `stdin` (if any) from a thread. Returns stdout bytes, or the first stderr line on failure.
fn run_ffmpeg(args: &[&str], stdin: Option<&[u8]>) -> Result<Vec<u8>, String> {
    let mut child = cmd::command("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error"])
        .args(args)
        .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => "ffmpeg not found on PATH".to_string(),
            _ => format!("cannot start ffmpeg: {e}"),
        })?;
    let (stdout, stderr, stdin_pipe) = (child.stdout.take(), child.stderr.take(), child.stdin.take());
    let mut out = Vec::new();
    let err = std::thread::scope(|s| {
        if let (Some(mut pipe), Some(data)) = (stdin_pipe, stdin) {
            // A write error means ffmpeg closed stdin early; its exit status and stderr report why.
            s.spawn(move || {
                let _ = pipe.write_all(data);
            });
        }
        let err_thread = stderr.map(|mut p| {
            s.spawn(move || {
                let mut buf = Vec::new();
                let _ = p.read_to_end(&mut buf);
                buf
            })
        });
        if let Some(mut p) = stdout {
            let _ = p.read_to_end(&mut out);
        }
        err_thread.and_then(|h| h.join().ok()).unwrap_or_default()
    });
    let status = child.wait().map_err(|e| format!("ffmpeg wait failed: {e}"))?;
    if status.success() {
        return Ok(out);
    }
    let text = String::from_utf8_lossy(&err);
    Err(text.lines().next().map_or_else(|| format!("ffmpeg exited with {status}"), str::to_string))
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

    #[test]
    fn neutral_render_returns_cache_without_spawning() {
        let cache = FrameCache { png: vec![1, 2, 3, 4, 5], width: 960, source: PathBuf::from("nope.mp4"), time_s: 1.0 };
        assert_eq!(render(&cache, &Adjustments::default()), Ok(vec![1, 2, 3, 4, 5]));
    }
}
