//! DirectShow device listing via ffmpeg (T8): the pure parsers of `-list_devices` / `-list_options` stderr and the
//! timed, windowless children that list devices, their formats and grab one still frame.
//!
//! Device names come from the system and are untrusted: they are never put in a shell; only alternative names that
//! `ffmpeg_args::dshow_input` accepts reach an argv, as one element.

use crate::editor::cmd::{command, run_limited, Limits};
use crate::engine::ffmpeg_args::{dshow_input, input_args, InputCaps};
use crate::engine::CaptureSource;
use crate::settings::DevFmt;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DevKind {
    Video,
    Audio,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DevEntry {
    pub name: String,
    pub alt: String,
    pub kind: DevKind,
}

pub const BUSY: &str = "The device is in use by another app"; // tr
pub const BLOCKED: &str = "Windows blocked access to this device. Settings > Privacy & security > Camera > Let desktop apps access your camera"; // tr
pub const DROPPED_NOTE: &str = "Some frames were dropped (device faster than encoding)"; // tr

/// Every enumeration child is killed after this.
pub const LIST_TIMEOUT: Duration = Duration::from_secs(10);
pub const PREVIEW_TIMEOUT: Duration = Duration::from_secs(8);
/// The preview frame is always this size (scaled, letterboxed), so its raw RGBA byte count is exact.
pub const PREVIEW_W: u32 = 640;
pub const PREVIEW_H: u32 = 360;
const MAX_STDERR: usize = 1 << 20;

/// The text after the `[dshow @ 0x…] ` prefix, or the line itself.
fn body(line: &str) -> &str {
    let l = line.trim_end();
    // only ffmpeg's `[dshow @ 0x…] ` prefix: a device name may itself start with `[`
    match l.find("] ") {
        Some(i) if l.starts_with('[') && l[..i].contains(" @ ") => &l[i + 2..],
        _ => l,
    }
}

/// `"<name>" (video|audio)` lines, each followed by `Alternative name "<alt>"`. Lenient: unknown lines are ignored and
/// a device whose alternative name is missing is skipped (only alt names are ever passed to ffmpeg).
pub fn parse_list_devices(stderr: &str) -> Vec<DevEntry> {
    let mut out = Vec::new();
    let mut pending: Option<(String, DevKind)> = None;
    for line in stderr.lines() {
        let b = body(line);
        let t = b.trim_start();
        if let Some(rest) = t.strip_prefix("Alternative name \"") {
            if let (Some((name, kind)), Some(alt)) = (pending.take(), rest.strip_suffix('"')) {
                if !alt.is_empty() {
                    out.push(DevEntry { name, alt: alt.to_string(), kind });
                }
            }
            continue;
        }
        // a new device line drops a pending one that had no alternative name
        pending = None;
        let kind = if t.ends_with("\" (video)") {
            DevKind::Video
        } else if t.ends_with("\" (audio)") {
            DevKind::Audio
        } else {
            continue;
        };
        if let Some(inner) = t.strip_prefix('"') {
            // the name may itself hold quotes: everything up to the last `" (`
            let end = inner.len() - "\" (video)".len();
            pending = Some((inner[..end].to_string(), kind));
        }
    }
    out
}

fn field<'a>(t: &'a str, key: &str) -> Option<&'a str> {
    t.split_whitespace().find_map(|w| w.strip_prefix(key))
}

/// One format per `vcodec=…`/`pixel_format=…` line, from its `max s=WxH fps=N`; deduplicated by size and fps (first
/// line wins) and sorted by pixels, then fps, both descending. `codec` is `mjpeg` or the real pixel format (yuyv422,
/// nv12 …) of a raw format; other codecs (h264 …) are skipped. The pixel format is kept for the label only: spec §3.2
/// lists no `-pixel_format` in the dshow input args, so it is not passed to ffmpeg.
pub fn parse_list_options(stderr: &str) -> Vec<DevFmt> {
    let mut out: Vec<DevFmt> = Vec::new();
    for line in stderr.lines() {
        let t = body(line).trim();
        let codec = match (field(t, "vcodec="), field(t, "pixel_format=")) {
            (Some("mjpeg"), _) => "mjpeg",
            (None, Some(p)) => p,
            _ => continue,
        };
        let Some(max) = t.find("max ").map(|i| &t[i + 4..]) else { continue };
        let Some((w, h)) = field(max, "s=").and_then(|s| s.split_once('x')) else { continue };
        let (Ok(w), Ok(h)) = (w.parse::<u32>(), h.parse::<u32>()) else { continue };
        let Some(fps) = field(max, "fps=").and_then(|f| f.parse::<f64>().ok()).filter(|f| f.is_finite() && *f >= 1.0) else { continue };
        if w == 0 || h == 0 || w > 16384 || h > 16384 || fps > 1000.0 {
            continue;
        }
        let f = DevFmt { w, h, fps: fps.round() as u32, codec: codec.into() };
        if !out.iter().any(|o| (o.w, o.h, o.fps) == (f.w, f.h, f.fps)) {
            out.push(f);
        }
    }
    out.sort_by_key(|f| std::cmp::Reverse((f.w as u64 * f.h as u64, f.fps)));
    out
}

/// The largest format within 1920×1080 at ≤ 60 fps (`f` sorted as `parse_list_options` returns it).
pub fn default_format(f: &[DevFmt]) -> Option<DevFmt> {
    f.iter().find(|x| x.w <= 1920 && x.h <= 1080 && x.fps <= 60).cloned()
}

/// The audio device that belongs to the video device: its name contains the video device's name.
pub fn preselect_audio(video_name: &str, audios: &[DevEntry]) -> Option<usize> {
    let v = video_name.trim().to_lowercase();
    if v.is_empty() {
        return None;
    }
    audios.iter().position(|a| a.name.to_lowercase().contains(&v))
}

/// A clear message for known dshow failures; None keeps the stderr tail. Strings UNVERIFIED (manual M-3).
pub fn map_error(stderr_tail: &str) -> Option<&'static str> {
    let t = stderr_tail.to_lowercase();
    if t.contains("already in use") || t.contains("device in use") {
        Some(BUSY)
    } else if t.contains("could not run graph") || t.contains("access is denied") {
        Some(BLOCKED)
    } else {
        None
    }
}

fn tail(stderr: &[u8]) -> String {
    let s = String::from_utf8_lossy(stderr);
    let lines: Vec<&str> = s.lines().filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(3)..].join("\n")
}

fn run(program: &str, args: &[String], timeout: Duration, max_out: usize, kill: &AtomicBool) -> Result<(Vec<u8>, Vec<u8>), String> {
    let mut c = command(program);
    c.args(args);
    let lim = Limits { max_out, max_err: MAX_STDERR, kill: Some(kill) };
    // dshow listing ends with a non-zero exit by design ("Immediate exit requested"): the text is the result
    run_limited(c, None, timeout, "The device did not answer in time", &lim).map(|(_, out, err)| (out, err)) // tr
}

/// Every dshow video and audio device. Windowless child, kill-on-close job, 10 s timeout; call it on a worker.
/// `kill` set: the child is killed and the result is `Err("cancelled")`.
pub fn list_devices(program: &str, kill: &AtomicBool) -> Result<Vec<DevEntry>, String> {
    let args = ["-hide_banner", "-list_devices", "true", "-f", "dshow", "-i", "dummy"].map(String::from);
    let (_, err) = run(program, &args, LIST_TIMEOUT, 0, kill)?;
    Ok(parse_list_devices(&String::from_utf8_lossy(&err)))
}

/// The formats of video device `alt`.
pub fn list_options(program: &str, alt: &str, kill: &AtomicBool) -> Result<Vec<DevFmt>, String> {
    let input = dshow_input(alt, None)?;
    let args = ["-hide_banner", "-list_options", "true", "-f", "dshow", "-i", &input].map(String::from);
    let (_, err) = run(program, &args, LIST_TIMEOUT, 0, kill)?;
    let err = String::from_utf8_lossy(&err);
    let f = parse_list_options(&err);
    match (f.is_empty(), map_error(&err)) {
        (true, Some(m)) => Err(m.into()),
        _ => Ok(f),
    }
}

/// One still frame of video device `alt` as exactly `PREVIEW_W`x`PREVIEW_H` RGBA bytes (scaled to fit, letterboxed).
pub fn preview_rgba(program: &str, alt: &str, fmt: Option<&DevFmt>, kill: &AtomicBool) -> Result<Vec<u8>, String> {
    let src = CaptureSource::Device { video: alt.into(), audio: None, fmt: fmt.cloned() };
    let mut args = vec!["-hide_banner".to_string()];
    args.extend(input_args(&src, 30, &InputCaps::default())?);
    crate::engine::ffmpeg::fit_input_queue(program, &mut args);
    let (w, h) = (PREVIEW_W, PREVIEW_H);
    let vf = format!("scale={w}:{h}:force_original_aspect_ratio=decrease,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2");
    args.extend(["-frames:v", "1", "-vf", &vf, "-pix_fmt", "rgba", "-f", "rawvideo", "pipe:1"].map(String::from));
    let want = (w * h * 4) as usize;
    let (out, err) = run(program, &args, PREVIEW_TIMEOUT, want + 1, kill)?;
    if out.len() != want {
        let t = tail(&err);
        return Err(map_error(&t).map_or_else(|| if t.is_empty() { "The device sent no picture".into() } else { t }, String::from)); // tr
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEVICES: &str = include_str!("../../tests/fixtures/dshow/list_devices.txt");
    const MJPEG: &str = include_str!("../../tests/fixtures/dshow/list_options_mjpeg.txt");
    const RAW: &str = include_str!("../../tests/fixtures/dshow/list_options_raw.txt");

    fn fmt(w: u32, h: u32, fps: u32, codec: &str) -> DevFmt {
        DevFmt { w, h, fps, codec: codec.into() }
    }

    #[test]
    fn parse_list_devices_fixtures() {
        let d = parse_list_devices(DEVICES);
        let names: Vec<(&str, DevKind)> = d.iter().map(|e| (e.name.as_str(), e.kind)).collect();
        assert_eq!(
            names,
            [
                ("Integrated Camera", DevKind::Video),
                ("Cam Link 4K", DevKind::Video),
                ("Cam Link 4K", DevKind::Video),
                ("Caméra \"Pro\" 摄像头", DevKind::Video),
                ("Microphone (Realtek(R) Audio)", DevKind::Audio),
                ("Digital Audio Interface (Cam Link 4K)", DevKind::Audio),
            ]
        );
        // duplicate friendly names stay apart by their alternative names
        assert_ne!(d[1].alt, d[2].alt);
        assert!(d.iter().all(|e| e.alt.starts_with('@') && dshow_input(&e.alt, None).is_ok()), "{d:?}");
    }

    #[test]
    fn parser_skips_entries_without_alt_name() {
        let d = parse_list_devices("[dshow @ 1] \"No Alt\" (video)\n[dshow @ 1] \"Has Alt\" (audio)\n[dshow @ 1]   Alternative name \"@a\"\n");
        assert_eq!(d, [DevEntry { name: "Has Alt".into(), alt: "@a".into(), kind: DevKind::Audio }]);
        assert!(parse_list_devices(DEVICES).iter().all(|e| e.name != "OBS Virtual Camera"));
        assert!(parse_list_devices("\"x\" (video)\n  Alternative name \"\"\n").is_empty(), "empty alt");
    }

    #[test]
    fn parse_list_options_dedup_sort() {
        assert_eq!(
            parse_list_options(MJPEG),
            [fmt(3840, 2160, 30, "mjpeg"), fmt(1920, 1080, 120, "mjpeg"), fmt(1920, 1080, 60, "mjpeg"), fmt(1920, 1080, 30, "mjpeg"), fmt(1280, 720, 30, "mjpeg")]
        );
        assert_eq!(parse_list_options(RAW), [fmt(640, 480, 30, "yuyv422"), fmt(320, 240, 30, "yuyv422")]);
        assert!(parse_list_options("vcodec=h264 min s=1x1 fps=1 max s=1920x1080 fps=30\nvcodec=mjpeg max s=0x0 fps=30\ngarbage").is_empty());
    }

    #[test]
    fn bracketed_device_names_survive() {
        let d = parse_list_devices("[dshow @ 1] \"[HD] Cam\" (video)\n[dshow @ 1]   Alternative name \"@a\"\n\"[x] y\" (audio)\n  Alternative name \"@b\"\n");
        assert_eq!(d.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["[HD] Cam", "[x] y"]);
    }

    #[test]
    fn default_format_picks_1080p60_or_below() {
        assert_eq!(default_format(&parse_list_options(MJPEG)), Some(fmt(1920, 1080, 60, "mjpeg")));
        assert_eq!(default_format(&parse_list_options(RAW)), Some(fmt(640, 480, 30, "yuyv422")));
        assert_eq!(default_format(&[fmt(3840, 2160, 30, "mjpeg")]), None);
    }

    #[test]
    fn preselect_audio_by_name() {
        let d = parse_list_devices(DEVICES);
        let audios: Vec<DevEntry> = d.into_iter().filter(|e| e.kind == DevKind::Audio).collect();
        assert_eq!(preselect_audio("Cam Link 4K", &audios), Some(1));
        assert_eq!(preselect_audio("cam link 4k", &audios), Some(1));
        assert_eq!(preselect_audio("Integrated Camera", &audios), None);
        assert_eq!(preselect_audio("  ", &audios), None);
    }

    #[test]
    fn map_error_table() {
        assert_eq!(map_error(include_str!("../../tests/fixtures/dshow/busy.txt")), Some(BUSY));
        assert_eq!(map_error(include_str!("../../tests/fixtures/dshow/blocked.txt")), Some(BLOCKED));
        assert_eq!(map_error("Unknown input format: 'dshow'"), None);
    }
}
