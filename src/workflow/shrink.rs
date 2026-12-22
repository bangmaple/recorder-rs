//! The size limit of the Shrink step: what bitrate, height and frame rate fit a recording into `limit_mb`
//! (1 MB = 1 000 000 bytes), and the ffmpeg encoder arguments for that rate. Scaling and frame rate are filters, so the
//! one encode puts them into its filter graph.

use crate::editor::probe::MediaInfo;
use crate::engine::ffmpeg_args::OPENH264;
use crate::i18n::{tr, trf};

/// Share of the limit the streams may use; the rest is container overhead and encoder overshoot.
const HEADROOM: f64 = 0.95;
const AUDIO_BPS: u64 = 64_000;
/// Below this the picture is unreadable: the limit cannot be met.
const MIN_VIDEO_BPS: u64 = 150_000;
/// Bits per pixel a height needs before the ladder goes lower.
const MIN_BPP: f64 = 0.03;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Budget {
    pub video_bps: u64,
    pub audio_bps: u64,
    pub height: u32,
    pub fps: u32,
}

/// None: the source already fits. Err: cannot fit, message names the smallest MB that would. `extra_s` is what the
/// encode adds to the source's length (the intro card).
pub fn budget(info: &MediaInfo, extra_s: f64, limit_mb: u32) -> Result<Option<Budget>, String> {
    if info.duration_s <= 0.0 || info.width == 0 || info.height == 0 {
        return Err(tr("This file has no video with a known length to shrink").into_owned());
    }
    let target = f64::from(limit_mb) * 1_000_000.0 * HEADROOM;
    if extra_s == 0.0 && info.size_bytes as f64 <= target {
        return Ok(None);
    }
    let total_s = info.duration_s + extra_s;
    let audio_bps = if info.acodec.is_some() { AUDIO_BPS } else { 0 };
    let video_bps = (target * 8.0 / total_s) as u64;
    let video_bps = video_bps.saturating_sub(audio_bps);
    if video_bps < MIN_VIDEO_BPS {
        let min_mb = ((MIN_VIDEO_BPS + audio_bps) as f64 * total_s / 8.0 / HEADROOM / 1_000_000.0).ceil() as u64;
        return Err(trf("Cannot fit in {0} MB: the smallest possible size is about {1} MB", &[&limit_mb, &min_mb]));
    }
    let fps = if info.fps > 0.0 { (info.fps.min(30.0).round() as u32).max(1) } else { 30 };
    // never upscaled, and never below 720p unless the source already is
    let floor = info.height.min(720);
    let height = [info.height.min(1080), 900, 720]
        .into_iter()
        .filter(|&h| h >= floor && h <= info.height)
        .find(|&h| {
            let width = f64::from(info.width) * f64::from(h) / f64::from(info.height);
            video_bps as f64 / (width * f64::from(h) * f64::from(fps)) >= MIN_BPP
        })
        .unwrap_or(floor);
    Ok(Some(Budget { video_bps, audio_bps, height, fps }))
}

/// Encoder, rate and container arguments for `b`; `encoder` is the software H.264 encoder of this ffmpeg.
pub fn rate_args(b: &Budget, encoder: &str) -> Vec<String> {
    let mut args: Vec<String> = ["-c:v", encoder, "-pix_fmt", "yuv420p"].map(String::from).to_vec();
    // libopenh264 aims at a quality unless it is told to hold the bitrate
    if encoder == OPENH264 {
        args.extend(["-rc_mode", "bitrate", "-allow_skip_frames", "1"].map(String::from));
    }
    for (flag, bps) in [("-b:v", b.video_bps), ("-maxrate", b.video_bps * 6 / 5), ("-bufsize", b.video_bps * 2)] {
        args.extend([flag.to_string(), bps.to_string()]);
    }
    if b.audio_bps == 0 {
        args.push("-an".into());
    } else {
        args.extend(["-c:a".into(), "aac".into(), "-b:a".into(), b.audio_bps.to_string()]);
    }
    args.extend(["-movflags", "+faststart"].map(String::from));
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(width: u32, height: u32, fps: f64, duration_s: f64, size_bytes: u64) -> MediaInfo {
        MediaInfo {
            duration_s,
            width,
            height,
            fps,
            fps_num: 0,
            fps_den: 0,
            pix_fmt: "yuv420p".into(),
            vcodec: "h264".into(),
            acodec: Some("aac".into()),
            bit_rate: None,
            size_bytes,
        }
    }

    #[test]
    fn small_source_is_left_alone() {
        let small = info(1920, 1080, 60.0, 20.0, 9_500_000);
        assert_eq!(budget(&small, 0.0, 10), Ok(None));
        assert!(matches!(budget(&small, 3.0, 10), Ok(Some(_))), "an added intro must be encoded");
        assert!(matches!(budget(&info(1920, 1080, 60.0, 20.0, 9_500_001), 0.0, 10), Ok(Some(_))));
    }

    #[test]
    fn ladder_drops_to_720_not_below() {
        let long = info(1920, 1080, 60.0, 120.0, 100_000_000);
        // 10 MB * 0.95 * 8 / 120 s = 633 333 bit/s, less 64 000 of audio
        assert_eq!(budget(&long, 0.0, 10), Ok(Some(Budget { video_bps: 569_333, audio_bps: 64_000, height: 720, fps: 30 })));
        assert_eq!(budget(&info(640, 480, 25.0, 120.0, 100_000_000), 0.0, 10).map(|b| b.map(|b| (b.height, b.fps))), Ok(Some((480, 25))));
        // room to spare: the source height, capped at 1080
        assert_eq!(budget(&info(3840, 2160, 60.0, 10.0, 100_000_000), 0.0, 10).map(|b| b.map(|b| b.height)), Ok(Some(1080)));
        // 1.9 Mbit/s is too thin for 1080p30 and enough for 900p30
        assert_eq!(budget(&info(1920, 1080, 30.0, 40.0, 100_000_000), 0.0, 10).map(|b| b.map(|b| b.height)), Ok(Some(900)));
    }

    #[test]
    fn no_audio_gets_no_audio_rate() {
        let mut i = info(1920, 1080, 30.0, 120.0, 100_000_000);
        i.acodec = None;
        let b = budget(&i, 0.0, 10).ok().flatten().expect("a budget");
        assert_eq!((b.video_bps, b.audio_bps), (633_333, 0));
        let args = rate_args(&b, "libx264");
        assert!(args.contains(&"-an".to_string()) && !args.contains(&"-c:a".to_string()), "{args:?}");
    }

    #[test]
    fn impossible_limit_says_the_minimum() {
        let err = budget(&info(1920, 1080, 30.0, 3600.0, 2_000_000_000), 0.0, 5).expect_err("5 MB for an hour");
        assert!(err.contains("MB"), "{err}");
        // (150 000 + 64 000) bit/s * 3600 s / 8 / 0.95 = 101.4 MB
        assert!(err.contains("102"), "{err}");
        assert!(matches!(budget(&info(1920, 1080, 30.0, 3600.0, 2_000_000_000), 0.0, 102), Ok(Some(_))));
    }

    #[test]
    fn zero_duration_is_an_error() {
        assert!(budget(&info(1920, 1080, 30.0, 0.0, 1), 0.0, 10).is_err());
        assert!(budget(&info(0, 0, 0.0, 10.0, 100_000_000), 0.0, 10).is_err(), "no video");
    }

    #[test]
    fn rate_args_cap_the_rate() {
        let b = Budget { video_bps: 500_000, audio_bps: 64_000, height: 720, fps: 30 };
        let line = rate_args(&b, "libx264").join(" ");
        for part in ["-c:v libx264", "-b:v 500000", "-maxrate 600000", "-bufsize 1000000", "-c:a aac", "-b:a 64000", "-movflags +faststart"] {
            assert!(line.contains(part), "{part} missing from {line}");
        }
        assert!(!line.contains("-rc_mode"), "{line}");
        assert!(rate_args(&b, "libopenh264").join(" ").contains("-rc_mode bitrate"));
    }
}
