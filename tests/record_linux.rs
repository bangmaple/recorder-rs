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
    // a Wayland session would otherwise record the screen through the portal (L2.4)
    std::env::set_var("RECORDER_CAPTURE", "x11");
    Settings { source: CaptureSource::Fullscreen, audio: AudioSource::System, fps: 30, encoder: EncoderPref::Auto, codec: Codec::H264, ..Settings::default() }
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

/// L4.1 on a machine with a GPU: what Auto picks (set `RECORDER_EXPECT_ENCODER=Nvenc|Vaapi|Software` to assert it) and a
/// 2 s recording with the encoder forced to VA-API (a failure to find a working render node falls back with a notice,
/// so the recorder's own info line is printed and the encoder named in it checked).
#[test]
#[ignore = "needs a reachable X server and a VA-API render node: set RECORDER_X11=:0"]
fn auto_encoder_and_forced_vaapi_record_two_seconds() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let auto = engine::ffmpeg::probe_encoder(Codec::H264);
    println!("Auto picks {auto:?}");
    if let Ok(want) = std::env::var("RECORDER_EXPECT_ENCODER") {
        assert_eq!(format!("{:?}", auto.expect("probe")), want);
    }
    let (dir, out) = scratch("vaapi");
    let s = Settings { encoder: EncoderPref::Vaapi, audio: AudioSource::None, ..settings() };
    let rec = engine::start(&s, &out).expect("start");
    let info_line = rec.info();
    println!("{info_line}");
    std::thread::sleep(Duration::from_secs(2));
    let stopped = rec.stop();
    let info = probe(&out);
    let size = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
    let _ = std::fs::remove_dir_all(&dir);
    stopped.expect("stop");
    let info = info.expect("ffprobe");
    println!("VAAPI clip: duration {:.2} s, {}x{}, v={}, {size} bytes", info.duration_s, info.width, info.height, info.vcodec);
    assert!(info_line.contains("h264_vaapi"), "VA-API did not run: {info_line}");
    assert!((info.duration_s - 2.0).abs() <= 0.5, "duration {}", info.duration_s);
    assert_eq!(info.vcodec, "h264");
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

/// M-L3 on a real Wayland desktop: the portal picker, then 3 s of the chosen screen. Needs a person at the machine to pick a
/// screen in the dialog; the clip is probed (streams, duration, size) and deleted, its pixels are never looked at.
/// `RECORDER_PORTAL=1 cargo test --test record_linux portal_records -- --ignored --nocapture` (a second run reuses the saved
/// permission and must show no picker).
#[test]
#[ignore = "opens the real screen picker; set RECORDER_PORTAL=1 and answer it"]
fn portal_records_three_seconds_of_the_chosen_screen() {
    if std::env::var("RECORDER_PORTAL").is_err() {
        return;
    }
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("RECORDER_CAPTURE", "portal");
    let s = Settings { source: CaptureSource::Fullscreen, audio: AudioSource::None, fps: 30, encoder: EncoderPref::Auto, codec: Codec::H264, ..Settings::default() };
    let (dir, out) = scratch("portal");
    let started = std::time::Instant::now();
    let rec = engine::start(&s, &out);
    println!("start took {:.1} s (the picker's wait is included)", started.elapsed().as_secs_f32());
    let rec = rec.expect("start (an unanswered or cancelled picker fails here)");
    std::thread::sleep(Duration::from_secs(3));
    let stopped = rec.stop();
    let info = probe(&out);
    let _ = std::fs::remove_dir_all(&dir);
    stopped.expect("stop");
    let info = info.expect("ffprobe");
    println!("duration {:.2} s, {}x{}, v={}", info.duration_s, info.width, info.height, info.vcodec);
    assert!((info.duration_s - 3.0).abs() <= 0.7, "duration {}", info.duration_s);
}
