//! Trim idle: ffmpeg finds the stretches where the picture stands still and nothing is heard, and a re-encode keeps
//! only a few seconds of each. The recording itself is only read.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use crate::editor::adjust::Adjustments;
use crate::editor::cmd::{export_command, run_limited, Limits};
use crate::editor::export::{auto_encoder, export_new};
use crate::editor::probe::probe_lenient;
use crate::editor::project::{build_export_args, total_duration_s, validate, Clip, EditProject, Output, SubtitleMode};
use crate::engine::ffmpeg_args::Encoder;
use crate::settings::{Codec, Quality};

/// A shorter still stretch is left alone; also the detectors' minimum length (their `d=`).
pub const MIN_IDLE_S: f64 = 10.0;
pub const MAX_CUTS: usize = 60; // the Windows command line ends at 32767 characters

/// ffmpeg arguments that only measure: the detectors report on stderr, nothing is written.
pub fn detect_args(video: &Path, has_audio: bool) -> Vec<String> {
    let min = MIN_IDLE_S;
    let mut a: Vec<String> = ["-hide_banner", "-nostats", "-i"].map(String::from).into();
    a.push(video.to_string_lossy().into_owned());
    a.extend(["-map".into(), "0:v:0".into(), "-vf".into(), format!("freezedetect=n=-60dB:d={min}")]);
    if has_audio {
        a.extend(["-map".into(), "0:a:0".into(), "-af".into(), format!("silencedetect=noise=-35dB:d={min}")]);
    }
    a.extend(["-f", "null", "-"].map(String::from));
    a
}

/// The number after `key` on a detector line.
fn value_after(line: &str, key: &str) -> Option<f64> {
    let rest = &line[line.find(key)? + key.len()..];
    rest.split_whitespace().next()?.parse().ok().filter(|v: &f64| v.is_finite())
}

/// The `<name>_start`/`<name>_end` pairs within the file; one that never ends lasts to the end.
fn stretches(stderr: &str, name: &str, duration_s: f64) -> Vec<(f64, f64)> {
    let (start_key, end_key) = (format!("{name}_start: "), format!("{name}_end: "));
    let (mut found, mut open) = (Vec::new(), None);
    for line in stderr.lines() {
        if let Some(s) = value_after(line, &start_key) {
            open = Some(s.clamp(0.0, duration_s));
        } else if let (Some(e), Some(s)) = (value_after(line, &end_key), open) {
            found.push((s, e.clamp(s, duration_s)));
            open = None;
        }
    }
    found.extend(open.map(|s| (s, duration_s)));
    found
}

/// The (still, silent) stretches of a `detect_args` run.
#[allow(clippy::type_complexity)]
pub fn parse_detect(stderr: &str, duration_s: f64) -> (Vec<(f64, f64)>, Vec<(f64, f64)>) {
    (stretches(stderr, "freeze", duration_s), stretches(stderr, "silence", duration_s))
}

/// Segments to keep; None when nothing is worth cutting. `silent` is None for a recording without audio.
pub fn keep_segments(still: &[(f64, f64)], silent: Option<&[(f64, f64)]>, duration_s: f64, keep_s: f64) -> Option<Vec<(f64, f64)>> {
    let idle: Vec<(f64, f64)> = match silent {
        None => still.to_vec(),
        Some(silent) => still
            .iter()
            .flat_map(|&(a, b)| silent.iter().map(move |&(c, d)| (a.max(c), b.min(d))))
            .collect(),
    };
    let mut cuts: Vec<(f64, f64)> = idle
        .into_iter()
        .filter(|(a, b)| b - a > MIN_IDLE_S.max(keep_s))
        .map(|(a, b)| (a + keep_s / 2.0, b - keep_s / 2.0))
        .collect();
    if cuts.is_empty() {
        return None;
    }
    cuts.sort_by(|a, b| (b.1 - b.0).total_cmp(&(a.1 - a.0)));
    cuts.truncate(MAX_CUTS);
    cuts.sort_by(|a, b| a.0.total_cmp(&b.0));
    let ends = cuts.iter().map(|c| c.0).chain([duration_s]);
    let starts = [0.0].into_iter().chain(cuts.iter().map(|c| c.1));
    Some(starts.zip(ends).filter(|(a, b)| b > a).collect())
}

/// The last lines ffmpeg wrote, for the error message.
fn tail(stderr: &str) -> String {
    let lines: Vec<&str> = stderr.lines().filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(3)..].join("; ")
}

/// Writes `<stem>_trimmed.mp4` with the idle stretches shortened to `keep_s` seconds and returns its path; None when
/// nothing is worth cutting. `on_progress` covers the re-encode only (the detectors report none).
pub fn trim(
    video: &Path,
    keep_s: f64,
    fallback: Option<&Path>,
    on_progress: &mut dyn FnMut(f64),
    cancel: &AtomicBool,
) -> Result<Option<PathBuf>, String> {
    let info = probe_lenient(video)?;
    let duration_s = info.duration_s;
    if info.width == 0 || duration_s <= MIN_IDLE_S {
        return Ok(None);
    }
    let has_audio = info.acodec.is_some();
    let mut cmd = export_command("ffmpeg");
    cmd.args(detect_args(video, has_audio));
    // The whole file is decoded at low priority: allow well over its own length.
    let timeout = Duration::from_secs(600 + 4 * duration_s as u64);
    let limits = Limits { max_out: 0, max_err: 4 << 20, kill: Some(cancel) };
    let (status, _, stderr) = run_limited(cmd, None, timeout, "ffmpeg timed out while looking for idle stretches", &limits)?;
    let stderr = String::from_utf8_lossy(&stderr);
    if !status.success() {
        return Err(format!("ffmpeg could not read the recording: {}", tail(&stderr)));
    }
    let (still, silent) = parse_detect(&stderr, duration_s);
    let Some(segments) = keep_segments(&still, has_audio.then_some(silent.as_slice()), duration_s, keep_s) else {
        return Ok(None);
    };
    let project = EditProject {
        clips: vec![Clip { path: video.to_path_buf(), info, segments }],
        adjust: Adjustments::default(),
        output: Output {
            fps: None,
            smooth_fps: false,
            scale: None,
            codec: Codec::H264,
            codec_auto: false,
            opus: false,
            quality: Quality::Balanced,
            subtitles: SubtitleMode::None,
        },
    };
    validate(&project)?;
    let encoder = auto_encoder(Codec::H264);
    if encoder == Encoder::Software {
        // settles libx264 or libopenh264 before the arguments name it
        let _ = crate::engine::ffmpeg::software_encoder(Codec::H264);
    }
    let args = |part: &Path| build_export_args(&project, encoder, part);
    export_new(video, "trimmed", fallback, total_duration_s(&project), &args, on_progress, cancel).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Lines as ffmpeg 9.0 prints them; the last freeze never ends.
    const LINES: &str = "\
[Parsed_silencedetect_0 @ 0x7f491c004a80] silence_start: -0.0213
[Parsed_freezedetect_0 @ 0x7f4918004a80] lavfi.freezedetect.freeze_start: 5
[Parsed_silencedetect_0 @ 0x7f491c004a80] silence_end: 25.000068 | silence_duration: 25.021368
[Parsed_freezedetect_0 @ 0x7f4918004a80] lavfi.freezedetect.freeze_duration: 20
[Parsed_freezedetect_0 @ 0x7f4918004a80] lavfi.freezedetect.freeze_end: 25
[silencedetect @ 0x55d0] silence_start: 41.5
[freezedetect @ 0x55d1] lavfi.freezedetect.freeze_start: 40.25
";

    #[test]
    fn parses_freeze_and_silence_lines() {
        let (still, silent) = parse_detect(LINES, 60.0);
        assert_eq!(still, [(5.0, 25.0), (40.25, 60.0)]);
        assert_eq!(silent, [(0.0, 25.000068), (41.5, 60.0)]);
    }

    #[test]
    fn detect_args_listen_only_when_there_is_audio() {
        let with = detect_args(Path::new("a b.mp4"), true).join(" ");
        assert!(with.contains("-i a b.mp4") && with.contains("freezedetect=n=-60dB:d=10"), "{with}");
        assert!(with.contains("silencedetect=noise=-35dB:d=10") && with.ends_with("-f null -"), "{with}");
        let without = detect_args(Path::new("a.mp4"), false).join(" ");
        assert!(!without.contains("silencedetect") && !without.contains("0:a"), "{without}");
    }

    #[test]
    fn idle_is_the_overlap() {
        let kept = keep_segments(&[(10.0, 40.0)], Some(&[(20.0, 50.0)]), 60.0, 4.0);
        assert_eq!(kept, Some(vec![(0.0, 22.0), (38.0, 60.0)]));
    }

    #[test]
    fn short_stretches_stay() {
        assert_eq!(keep_segments(&[(10.0, 18.0)], None, 60.0, 3.0), None);
        // longer than MIN_IDLE_S but not longer than what is kept
        assert_eq!(keep_segments(&[(10.0, 30.0)], None, 60.0, 25.0), None);
        assert_eq!(keep_segments(&[(10.0, 40.0)], Some(&[]), 60.0, 3.0), None);
    }

    #[test]
    fn no_audio_uses_stillness() {
        assert_eq!(keep_segments(&[(10.0, 40.0)], None, 60.0, 4.0), Some(vec![(0.0, 12.0), (38.0, 60.0)]));
    }

    #[test]
    fn cuts_are_capped() {
        // 100 idle stretches, the later the longer
        let still: Vec<(f64, f64)> = (0..100).map(|i| (f64::from(i) * 200.0, f64::from(i) * 200.0 + 20.0 + f64::from(i))).collect();
        let kept = keep_segments(&still, None, 20_000.0, 4.0).unwrap_or_default();
        assert_eq!(kept.len(), MAX_CUTS + 1);
        assert_eq!(kept.first(), Some(&(0.0, 8002.0)), "the 40 shortest stretches stay whole");
        assert!(kept.windows(2).all(|w| w[0].1 < w[1].0), "in order: {kept:?}");
    }
}
