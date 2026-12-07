//! Real X11 recording on Linux (L1.3): ffmpeg x11grab plus the parec system-sound backend, probed with ffprobe.
//! Needs a reachable X server (Xwayland counts): run with `RECORDER_X11=:0 cargo test --test record_linux -- --ignored --nocapture`.
//! Silence is fine: the asserts are about streams and duration, never about picture or sound content.
#![cfg(target_os = "linux")]

use recorder::editor::probe::probe;
use recorder::engine::{self, CaptureSource};
use recorder::settings::{AudioSource, Codec, EncoderPref, Settings};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

/// One screen and one audio device: the two tests never record at the same time.
static SERIAL: Mutex<()> = Mutex::new(());

fn settings() -> Settings {
    let display = std::env::var("RECORDER_X11").expect("set RECORDER_X11 to the X display, e.g. RECORDER_X11=:0");
    // the engine reads $DISPLAY (video_input::x11_display); the tests are serialised and set the same value
    std::env::set_var("DISPLAY", display);
    // Forced Software never runs the encoder probe, so `encoder_name` would fall back to a libx264 this ffmpeg may lack:
    // resolve the software encoder first (gap reported for L1.1, see the ledger line of L1.3).
    engine::ffmpeg::software_encoder(Codec::H264).expect("a software H.264 encoder");
    Settings { source: CaptureSource::Fullscreen, audio: AudioSource::System, fps: 30, encoder: EncoderPref::Software, codec: Codec::H264, ..Settings::default() }
}

fn scratch(tag: &str) -> (PathBuf, PathBuf) {
    let d = std::env::temp_dir().join(format!("rec-linux-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    let out = d.join("clip.mp4");
    (d, out)
}

#[test]
#[ignore = "needs a reachable X server: set RECORDER_X11=:0"]
fn x11_records_two_seconds_with_system_sound_and_probe_validates() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (dir, out) = scratch("one");
    let rec = engine::start(&settings(), &out).expect("start");
    std::thread::sleep(Duration::from_secs(2));
    let stopped = rec.stop();
    let info = probe(&out);
    let _ = std::fs::remove_dir_all(&dir);
    stopped.expect("stop");
    let info = info.expect("ffprobe");
    println!("duration {:.2} s, {}x{}, v={} a={:?}", info.duration_s, info.width, info.height, info.vcodec, info.acodec);
    assert!((info.duration_s - 2.0).abs() <= 0.5, "duration {}", info.duration_s);
    assert!(!info.vcodec.is_empty());
    assert!(info.acodec.is_some(), "no audio stream");
}

#[test]
#[ignore = "needs a reachable X server: set RECORDER_X11=:0"]
fn pause_resume_joins_parts_on_linux() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (dir, out) = scratch("pause");
    let mut rec = engine::start(&settings(), &out).expect("start");
    std::thread::sleep(Duration::from_millis(1500));
    rec.pause().expect("pause");
    std::thread::sleep(Duration::from_millis(700)); // not recorded
    rec.resume().expect("resume");
    std::thread::sleep(Duration::from_millis(1500));
    let stopped = rec.stop();
    let info = probe(&out);
    let leftovers: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    let _ = std::fs::remove_dir_all(&dir);
    stopped.expect("stop");
    let info = info.expect("ffprobe");
    println!("joined duration {:.2} s, files after stop {leftovers:?}", info.duration_s);
    assert!((info.duration_s - 3.0).abs() <= 0.8, "duration {} (paused time must not count)", info.duration_s);
    assert!(info.acodec.is_some(), "no audio stream");
    assert_eq!(leftovers, ["clip.mp4"], "parts or lists left behind");
}
