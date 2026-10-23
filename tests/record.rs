use recorder::engine;
use recorder::settings::Settings;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

/// Returns (video codec, audio codec, container duration in seconds, video avg fps).
pub fn probe(path: &Path) -> (String, Option<String>, f64, f64) {
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-show_entries", "stream=codec_name,codec_type,avg_frame_rate:format=duration", "-of", "json"])
        .arg(path)
        .output()
        .expect("run ffprobe");
    assert!(out.status.success(), "ffprobe failed: {}", String::from_utf8_lossy(&out.stderr));
    let j: Value = serde_json::from_slice(&out.stdout).expect("ffprobe json");
    let streams = j["streams"].as_array().expect("streams");
    let find = |kind: &str| streams.iter().find(|s| s["codec_type"] == kind);
    let v = find("video").expect("video stream");
    let vcodec = v["codec_name"].as_str().unwrap_or_default().to_string();
    let fps = {
        let r = v["avg_frame_rate"].as_str().unwrap_or("0/1");
        let (n, d) = r.split_once('/').unwrap_or((r, "1"));
        let (n, d): (f64, f64) = (n.parse().unwrap_or(0.0), d.parse().unwrap_or(1.0));
        if d == 0.0 { 0.0 } else { n / d }
    };
    let acodec = find("audio").and_then(|a| a["codec_name"].as_str()).map(String::from);
    let dur = j["format"]["duration"].as_str().and_then(|d| d.parse().ok()).unwrap_or(0.0);
    (vcodec, acodec, dur, fps)
}

fn out_path(name: &str) -> PathBuf {
    let p = std::env::temp_dir().join(name);
    let _ = std::fs::remove_file(&p);
    p
}

#[test]
#[ignore = "needs a display, GPU encoder and render device"]
fn ffmpeg_records_5s_with_system_audio() {
    let out = out_path("recorder_ffmpeg_5s.mp4");
    let rec = engine::start(&Settings::default(), &out).expect("start");
    std::thread::sleep(Duration::from_secs(5));
    rec.stop().expect("stop");
    let (v, a, dur, fps) = probe(&out);
    println!("vcodec={v} acodec={a:?} duration={dur} fps={fps}");
    assert_eq!(v, "hevc");
    assert_eq!(a.as_deref(), Some("aac"));
    // ffmpeg needs ~0.35 s to start pulling frames, and audio is gated until then (A/V sync).
    assert!((4.2..=5.5).contains(&dur), "duration {dur}");
    assert!(fps >= 54.0, "fps {fps}");
}

#[test]
#[ignore = "needs a display, GPU encoder and render device"]
fn ffmpeg_h264_with_system_audio_keeps_full_duration() {
    let out = out_path("recorder_ffmpeg_h264_5s.mp4");
    let s = Settings { codec: recorder::settings::Codec::H264, ..Settings::default() };
    let rec = engine::start(&s, &out).expect("start");
    std::thread::sleep(Duration::from_secs(5));
    rec.stop().expect("stop");
    let (v, a, dur, fps) = probe(&out);
    println!("vcodec={v} acodec={a:?} duration={dur} fps={fps}");
    assert_eq!(v, "h264");
    assert_eq!(a.as_deref(), Some("aac"));
    assert!((4.2..=5.5).contains(&dur), "duration {dur}");
    assert!(fps >= 54.0, "fps {fps}");
}

#[test]
#[ignore = "needs a display, GPU encoder and render device"]
fn ffmpeg_short_recording_stops_cleanly() {
    let out = out_path("recorder_ffmpeg_1s.mp4");
    let rec = engine::start(&Settings::default(), &out).expect("start");
    std::thread::sleep(Duration::from_secs(1));
    let t = Instant::now();
    rec.stop().expect("stop");
    assert!(t.elapsed() < Duration::from_secs(10));
    assert!(out.exists());
}

fn native_settings() -> Settings {
    Settings { engine: recorder::settings::Engine::Native, ..Settings::default() }
}

#[test]
#[ignore = "needs a display, GPU encoder and render device"]
fn native_records_5s_with_system_audio() {
    let out = out_path("recorder_native_5s.mp4");
    let rec = engine::start(&native_settings(), &out).expect("start");
    std::thread::sleep(Duration::from_secs(5));
    rec.stop().expect("stop");
    let (v, a, dur, fps) = probe(&out);
    println!("vcodec={v} acodec={a:?} duration={dur} fps={fps}");
    assert_eq!(v, "hevc");
    assert_eq!(a.as_deref(), Some("aac"));
    assert!((dur - 5.0).abs() <= 0.5, "duration {dur}");
    assert!(fps >= 54.0, "fps {fps}");
}

#[test]
#[ignore = "needs a display, GPU encoder and render device"]
fn native_short_recording_stops_cleanly() {
    let out = out_path("recorder_native_1s.mp4");
    let rec = engine::start(&native_settings(), &out).expect("start");
    std::thread::sleep(Duration::from_secs(1));
    let t = Instant::now();
    rec.stop().expect("stop");
    assert!(t.elapsed() < Duration::from_secs(10));
    assert!(out.exists());
}

#[test]
#[ignore = "needs a display, GPU encoder and render device"]
fn native_h264_uses_high_profile() {
    let out = out_path("recorder_native_h264.mp4");
    let s = Settings { codec: recorder::settings::Codec::H264, fps: 30, ..native_settings() };
    let rec = engine::start(&s, &out).expect("start");
    std::thread::sleep(Duration::from_secs(2));
    rec.stop().expect("stop");
    let p = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v:0", "-show_entries", "stream=codec_name,profile", "-of", "csv=p=0"])
        .arg(&out)
        .output()
        .expect("run ffprobe");
    assert_eq!(String::from_utf8_lossy(&p.stdout).trim(), "h264,High");
}

#[test]
#[ignore = "needs a display and GPU encoder"]
fn ffmpeg_dying_at_start_flips_alive_within_2s() {
    // Output folder does not exist, so ffmpeg exits right away.
    let out = std::env::temp_dir().join("recorder-no-such-dir").join("x.mp4");
    let s = Settings { audio: recorder::settings::AudioSource::None, ..Settings::default() };
    let rec = engine::start(&s, &out).expect("start");
    let t = Instant::now();
    while rec.alive() {
        assert!(t.elapsed() < Duration::from_secs(2), "still alive");
        std::thread::sleep(Duration::from_millis(50));
    }
    let err = rec.stop().expect_err("ffmpeg exited with an error");
    println!("{err}");
}

#[test]
#[ignore = "needs a display and GPU encoder; skips when the host has a microphone"]
fn failed_start_leaves_no_file() {
    for engine_kind in [recorder::settings::Engine::Ffmpeg, recorder::settings::Engine::Native] {
        let out = out_path(&format!("recorder_failed_start_{engine_kind:?}.mp4"));
        let s = Settings { audio: recorder::settings::AudioSource::Mic, engine: engine_kind, ..Settings::default() };
        match engine::start(&s, &out) {
            Err(e) => {
                println!("{engine_kind:?}: {e}");
                assert!(!out.exists(), "{engine_kind:?} left {}", out.display());
            }
            Ok(rec) => {
                let _ = rec.stop();
            }
        }
    }
}
