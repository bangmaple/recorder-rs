//! The Mac's capture adapters on real hardware. Nothing here may raise a permission prompt: what needs a permission
//! reads it first and is skipped without it.
#![cfg(target_os = "macos")]

use recorder::audio::capture::AudioPipeline;
use recorder::capture::pacer::{Frame, FrameEvent, PixFmt};
use recorder::engine::ffmpeg_args::Encoder;
use recorder::engine::frame_capture::{self, FrameCapture, FrameSource};
use recorder::engine::{self, CaptureSource, Recorder};
use recorder::platform::macos::permissions;
use recorder::settings::{AudioSource, Codec, Settings};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

#[test]
fn the_displays_are_listed_without_any_permission() {
    let monitors = recorder::app::area_select::monitors();
    eprintln!("displays: {monitors:?}; permissions (screen, microphone status): {:?}", permissions());
    let main = recorder::platform::primary_size().expect("a main display");
    if monitors.is_empty() {
        return eprintln!("skipped: no display is awake");
    }
    assert!(monitors.iter().any(|m| (m.rect.w as u32, m.rect.h as u32) == main), "{main:?} {monitors:?}");
}

#[test]
fn the_windows_on_screen_are_listed_without_any_permission() {
    use recorder::capture::windows::{is_window, pickable, RealWindows, WindowSource};
    let raw = RealWindows.list();
    let rows = pickable(raw.clone(), None);
    // counts only: titles are private
    eprintln!("windows: {} listed, {} pickable", raw.len(), rows.len());
    assert!(!is_window(u64::MAX) && !is_window(u64::from(u32::MAX)), "no such window");
    let Some(w) = raw.first() else { return eprintln!("skipped: no window list in this session") };
    assert!(is_window(w.hwnd), "a listed window exists");
    assert!(rows.iter().all(|r| !recorder::settings::bad_exe(&r.exe)));
}

#[test]
#[ignore = "needs Screen Recording permission and ffmpeg on PATH: run it from Terminal"]
fn a_screen_an_area_and_a_pause_record_to_playable_files() {
    if !permissions().0 {
        return eprintln!("skipped: no Screen Recording permission");
    }
    let Some(m) = recorder::app::area_select::monitors().into_iter().next() else {
        return eprintln!("skipped: no display is awake");
    };
    let area = CaptureSource::Area { hmonitor: m.handle, crop: [100, 100, m.rect.w as u32 - 740, m.rect.h as u32 - 580] };
    use recorder::capture::windows::{pickable, RealWindows, WindowSource};
    let window = pickable(RealWindows.list(), None).first().map(|r| CaptureSource::Window { hwnd: r.hwnd });
    let all = [("full", Some(CaptureSource::Fullscreen)), ("area", Some(area)), ("window", window)];
    for (name, source) in all.into_iter().filter_map(|(n, s)| Some((n, s?))) {
        let out = std::env::temp_dir().join(format!("maccap-{name}.mp4"));
        let s = Settings { source, audio: AudioSource::System, fps: 30, ..Settings::default() };
        let mut rec = engine::start(&s, &out).expect("start");
        std::thread::sleep(Duration::from_secs(2));
        rec.pause().expect("pause");
        std::thread::sleep(Duration::from_secs(2));
        rec.resume().expect("resume");
        std::thread::sleep(Duration::from_secs(2));
        eprintln!("{name}: {}", rec.info());
        rec.stop().expect("stop");
        eprintln!("{name}: {} ({} bytes)", out.display(), std::fs::metadata(&out).expect("a file").len());
    }
}

#[test]
#[ignore = "needs Screen Recording and Microphone permission: run it from Terminal"]
fn system_sound_and_microphone_deliver_samples() {
    let (screen, mic) = permissions();
    if !screen || mic != 3 {
        return eprintln!("skipped: permissions {screen} {mic}");
    }
    for source in [AudioSource::System, AudioSource::Mic] {
        let (n, peak) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let (count, loudest) = (n.clone(), peak.clone());
        let p = AudioPipeline::start(source, None, None, Box::new(move |s| {
            count.fetch_add(s.len(), Ordering::Relaxed);
            loudest.fetch_max((s.iter().fold(0f32, |a, v| a.max(v.abs())) * 1e6) as usize, Ordering::Relaxed);
        }))
        .expect("open");
        std::thread::sleep(Duration::from_secs(2));
        p.stop();
        eprintln!("{source:?}: {} samples, peak {} millionths", n.load(Ordering::Relaxed), peak.load(Ordering::Relaxed));
        assert!(n.load(Ordering::Relaxed) > 96_000);
    }
}

/// Pictures that change every time, at the capture's size: what ScreenCaptureKit delivers, without the permission.
struct Fake(std::sync::atomic::AtomicU8);

impl FrameSource for Fake {
    fn recv(&self, _timeout: Duration) -> FrameEvent {
        std::thread::sleep(Duration::from_millis(30));
        let v = self.0.fetch_add(7, Ordering::Relaxed);
        FrameEvent::Frame(Frame { w: 320, h: 240, stride: 1280, format: PixFmt::Bgra, data: vec![v; 320 * 240 * 4] })
    }
}

#[test]
#[ignore = "needs ffmpeg and ffprobe on PATH"]
fn the_frame_pipe_records_and_cuts_the_pause() {
    let out = std::env::temp_dir().join("maccap-fake.mp4");
    let cap = FrameCapture { frames: Box::new(Fake(Default::default())), size: (320, 240), first: None, note: None, keepalive: Box::new(()) };
    let s = Settings { audio: AudioSource::None, fps: 30, codec: Codec::H264, ..Settings::default() };
    let mut rec = frame_capture::start_with("ffmpeg", Encoder::Software, &s, &out, cap).expect("start");
    std::thread::sleep(Duration::from_secs(2));
    rec.pause().expect("pause");
    std::thread::sleep(Duration::from_secs(2));
    rec.resume().expect("resume");
    std::thread::sleep(Duration::from_secs(2));
    Box::new(rec).stop().expect("stop");
    let probe = std::process::Command::new("ffprobe").args(["-v", "error", "-show_entries", "stream=codec_name,width,height:format=duration", "-of", "default=nw=1"]).arg(&out).output().expect("ffprobe");
    let text = String::from_utf8_lossy(&probe.stdout).into_owned();
    eprintln!("{text}");
    let secs: f64 = text.lines().find_map(|l| l.strip_prefix("duration=")).and_then(|v| v.parse().ok()).expect("a duration");
    assert!((3.0..5.0).contains(&secs), "6 s with 2 s paused, {secs} s in the file");
}
