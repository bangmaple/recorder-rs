use std::path::Path;

use serde_json::Value;

use super::cmd;

/// Facts about a media file, from ffprobe.
#[derive(Clone, Debug, PartialEq)]
pub struct MediaInfo {
    pub duration_s: f64,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub vcodec: String,
    pub acodec: Option<String>,
    pub bit_rate: Option<u64>,
    pub size_bytes: u64,
}

const SHOW_ENTRIES: &str =
    "stream=codec_type,codec_name,width,height,avg_frame_rate:format=duration,size,bit_rate";

/// Parses ffprobe `-of json` output. Pure: no process is spawned.
pub fn parse_probe_json(json: &str) -> Result<MediaInfo, String> {
    let root: Value = serde_json::from_str(json).map_err(|e| format!("bad ffprobe json: {e}"))?;
    let streams: &[Value] = root
        .get("streams")
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice);
    let of_type = |kind: &str| {
        streams
            .iter()
            .find(|s| s.get("codec_type").and_then(Value::as_str) == Some(kind))
    };
    let video = of_type("video").ok_or_else(|| "no video stream".to_string())?;
    let format = root.get("format");
    let format_str = |key: &str| format.and_then(|f| f.get(key)).and_then(Value::as_str);
    let stream_str = |s: &Value, key: &str| s.get(key).and_then(Value::as_str).map(str::to_string);

    Ok(MediaInfo {
        duration_s: format_str("duration")
            .and_then(|s| s.parse().ok())
            .unwrap_or(0.0),
        width: video
            .get("width")
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(0),
        height: video
            .get("height")
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(0),
        fps: stream_str(video, "avg_frame_rate").map_or(0.0, |r| parse_rate(&r)),
        vcodec: stream_str(video, "codec_name").unwrap_or_default(),
        acodec: of_type("audio").and_then(|a| stream_str(a, "codec_name")),
        bit_rate: format_str("bit_rate").and_then(|s| s.parse().ok()),
        size_bytes: format_str("size").and_then(|s| s.parse().ok()).unwrap_or(0),
    })
}

/// `"num/den"` to a float; `"0/0"` or anything malformed gives 0.0.
fn parse_rate(rate: &str) -> f64 {
    match rate.split_once('/') {
        Some((num, den)) => match (num.parse::<f64>(), den.parse::<f64>()) {
            (Ok(n), Ok(d)) if d != 0.0 => n / d,
            _ => 0.0,
        },
        None => 0.0,
    }
}

/// Runs ffprobe on `path` and parses the result.
pub fn probe(path: &Path) -> Result<MediaInfo, String> {
    let output = cmd::command("ffprobe")
        .args(["-v", "error", "-show_entries", SHOW_ENTRIES, "-of", "json"])
        .arg(path)
        .output()
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => "ffprobe not found on PATH".to_string(),
            _ => format!("failed to run ffprobe: {e}"),
        })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let first = stderr.lines().next().unwrap_or("").trim();
        return Err(if first.is_empty() {
            format!("ffprobe failed: {}", output.status)
        } else {
            first.to_string()
        });
    }
    parse_probe_json(&String::from_utf8_lossy(&output.stdout))
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIDEO_AUDIO: &str = r#"{
        "streams": [
            {"codec_type": "video", "codec_name": "hevc", "width": 3840, "height": 2160, "avg_frame_rate": "60/1"},
            {"codec_type": "audio", "codec_name": "aac"}
        ],
        "format": {"duration": "7.000000", "size": "2941379", "bit_rate": "3361576"}
    }"#;

    const NTSC: &str = r#"{
        "streams": [
            {"codec_type": "video", "codec_name": "h264", "width": 1920, "height": 1080, "avg_frame_rate": "30000/1001"}
        ],
        "format": {"duration": "10.010000", "size": "100", "bit_rate": "80000"}
    }"#;

    const VIDEO_ONLY_NO_BITRATE: &str = r#"{
        "streams": [
            {"codec_type": "video", "codec_name": "h264", "width": 640, "height": 360, "avg_frame_rate": "30/1"}
        ],
        "format": {"duration": "2.000000", "size": "5000"}
    }"#;

    const AUDIO_ONLY: &str = r#"{
        "streams": [{"codec_type": "audio", "codec_name": "aac"}],
        "format": {"duration": "2.000000", "size": "5000", "bit_rate": "128000"}
    }"#;

    const ZERO_FPS: &str = r#"{
        "streams": [
            {"codec_type": "video", "codec_name": "png", "width": 16, "height": 16, "avg_frame_rate": "0/0"}
        ],
        "format": {"duration": "0.000000", "size": "10", "bit_rate": "1"}
    }"#;

    #[test]
    fn parses_video_and_audio() {
        let info = parse_probe_json(VIDEO_AUDIO);
        assert_eq!(
            info,
            Ok(MediaInfo {
                duration_s: 7.0,
                width: 3840,
                height: 2160,
                fps: 60.0,
                vcodec: "hevc".to_string(),
                acodec: Some("aac".to_string()),
                bit_rate: Some(3_361_576),
                size_bytes: 2_941_379,
            })
        );
    }

    #[test]
    fn parses_ntsc_fps() {
        let fps = parse_probe_json(NTSC).map(|i| i.fps);
        assert!(
            matches!(fps, Ok(f) if (f - 29.97).abs() < 0.01),
            "fps was {fps:?}"
        );
    }

    #[test]
    fn zero_frame_rate_is_zero() {
        let fps = parse_probe_json(ZERO_FPS).map(|i| i.fps);
        assert_eq!(fps, Ok(0.0));
    }

    #[test]
    fn video_only_has_no_acodec() {
        let info = parse_probe_json(VIDEO_ONLY_NO_BITRATE);
        assert_eq!(
            info,
            Ok(MediaInfo {
                duration_s: 2.0,
                width: 640,
                height: 360,
                fps: 30.0,
                vcodec: "h264".to_string(),
                acodec: None,
                bit_rate: None,
                size_bytes: 5000,
            })
        );
    }

    #[test]
    fn no_video_stream_is_err() {
        assert_eq!(
            parse_probe_json(AUDIO_ONLY),
            Err("no video stream".to_string())
        );
    }

    #[test]
    fn bad_json_is_err() {
        assert!(parse_probe_json("not json").is_err());
    }

    /// Needs ffmpeg and ffprobe on PATH: `cargo test --lib probe -- --ignored`.
    #[test]
    #[ignore = "runs ffmpeg and ffprobe"]
    fn probe_generated_clip() -> Result<(), String> {
        let path = std::env::temp_dir().join("recorder_editor_probe_clip.mp4");
        let result = generate_and_probe(&path);
        let _ = std::fs::remove_file(&path);
        let info = result?;

        assert_eq!((info.width, info.height), (640, 360));
        assert!((info.fps - 30.0).abs() < 0.01, "fps was {}", info.fps);
        assert_eq!(info.vcodec, "h264");
        assert_eq!(info.acodec.as_deref(), Some("aac"));
        assert!(
            (info.duration_s - 2.0).abs() < 0.2,
            "duration was {}",
            info.duration_s
        );
        Ok(())
    }

    fn generate_and_probe(path: &Path) -> Result<MediaInfo, String> {
        let status = cmd::command("ffmpeg")
            .args([
                "-y",
                "-hide_banner",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=s=640x360:r=30:d=2",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=2",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-shortest",
            ])
            .arg(path)
            .status()
            .map_err(|e| format!("failed to run ffmpeg: {e}"))?;
        if !status.success() {
            return Err(format!("ffmpeg failed: {status}"));
        }
        probe(path)
    }
}
