use std::path::{Path, PathBuf};
use std::time::Duration;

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

/// Longest a preview ffmpeg may run before it is killed and the call fails with `preview timed out`.
pub const PREVIEW_TIMEOUT: Duration = Duration::from_secs(30);

/// Runs ffmpeg with `args`, feeding `stdin` (if any) from a thread. Returns stdout bytes, or the first stderr line on failure.
fn run_ffmpeg(args: &[&str], stdin: Option<&[u8]>) -> Result<Vec<u8>, String> {
    let all: Vec<&str> = ["-hide_banner", "-loglevel", "error"].into_iter().chain(args.iter().copied()).collect();
    run_program("ffmpeg", &all, stdin, PREVIEW_TIMEOUT)
}

/// Runs `program` with `args`; kills it and returns `preview timed out` once `timeout` has passed.
fn run_program(program: &str, args: &[&str], stdin: Option<&[u8]>, timeout: Duration) -> Result<Vec<u8>, String> {
    let mut c = cmd::command(program);
    c.args(args);
    // a preview must not slow a recording that is running (editing is allowed meanwhile)
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
        c.creation_flags(crate::engine::CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS);
    }
    let (status, out, err) = cmd::run_captured(c, stdin, timeout, "preview timed out")?;
    if status.success() {
        return Ok(out);
    }
    let text = String::from_utf8_lossy(&err);
    Err(text.lines().next().map_or_else(|| format!("{program} exited with {status}"), str::to_string))
}

/// Width in px from a PNG's IHDR chunk.
fn png_width(png: &[u8]) -> Option<u32> {
    let b: [u8; 4] = png.get(16..20)?.try_into().ok()?;
    Some(u32::from_be_bytes(b)).filter(|&w| w > 0 && png.starts_with(&[0x89, b'P', b'N', b'G']))
}

/// Decodes the frame at `time_s` of `source`, scaled down to at most `width` px wide (a narrower source is not
/// upscaled), as PNG. `FrameCache::width` is the real width, which is what `render` hands to the filter chain.
pub fn load_frame(source: &Path, time_s: f64, width: u32) -> Result<FrameCache, String> {
    let src = source.to_string_lossy();
    let (t, scale) = (format!("{time_s:.3}"), format!("scale='min({width},iw)':-2"));
    let png = run_ffmpeg(
        &["-ss", &t, "-i", &src, "-vf", &scale, "-frames:v", "1", "-f", "image2pipe", "-c:v", "png", "pipe:1"],
        None,
    )?;
    if png.is_empty() {
        return Err(format!("no frame at {time_s} s"));
    }
    let width = png_width(&png).ok_or_else(|| "preview frame is not a PNG".to_string())?;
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
    use std::time::Instant;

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
    fn png_width_reads_the_header() {
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13, b'I', b'H', b'D', b'R'];
        png.extend(320u32.to_be_bytes());
        png.extend(180u32.to_be_bytes());
        assert_eq!(png_width(&png), Some(320));
        assert_eq!(png_width(&png[..18]), None);
        assert_eq!(png_width(&[0u8; 40]), None);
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
