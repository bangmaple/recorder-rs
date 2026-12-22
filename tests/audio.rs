use recorder::audio::capture::AudioPipeline;
use recorder::settings::AudioSource;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

#[test]
#[ignore = "needs a default render device"]
fn system_audio_rate_is_48k() {
    let count = Arc::new(AtomicUsize::new(0));
    let c = count.clone();
    let p = AudioPipeline::start(
        AudioSource::System,
        None,
        None,
        Box::new(move |s| {
            c.fetch_add(s.len(), Ordering::Relaxed);
        }),
    )
    .expect("start");
    std::thread::sleep(Duration::from_secs(2));
    p.stop();
    let n = count.load(Ordering::Relaxed);
    assert!((182_400..=201_600).contains(&n), "got {n} samples");
}

/// Real ffmpeg: 2 s of a 1 kHz sine through the audio-only args gives an aac, 48 kHz file of about 2 s.
#[test]
#[ignore = "needs ffmpeg and ffprobe on PATH"]
fn audio_real_sine_2s() {
    use recorder::engine::{ffmpeg_args::{build_args, Encoder}, CaptureSource};
    use std::io::Write;
    let dir = std::env::temp_dir().join(format!("rec-sine-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join("t.m4a");
    let s = recorder::settings::Settings { source: CaptureSource::AudioOnly, ..Default::default() };
    let args = build_args(&s, Encoder::Software, true, &out, &Default::default()).unwrap();
    let mut c = std::process::Command::new("ffmpeg").args(&args).stdin(std::process::Stdio::piped()).stderr(std::process::Stdio::null()).spawn().unwrap();
    let mut pcm = Vec::new();
    for i in 0..96_000 {
        let v = (i as f32 * 2.0 * std::f32::consts::PI * 1000.0 / 48_000.0).sin() * 0.5;
        pcm.extend_from_slice(&v.to_le_bytes());
        pcm.extend_from_slice(&v.to_le_bytes());
    }
    c.stdin.take().unwrap().write_all(&pcm).unwrap();
    assert!(c.wait().unwrap().success());
    let o = std::process::Command::new("ffprobe").args(["-v", "error", "-show_entries", "stream=codec_name,sample_rate:format=duration", "-of", "default=nw=1"]).arg(&out).output().unwrap();
    let t = String::from_utf8_lossy(&o.stdout).to_string();
    let dur: f64 = t.lines().find_map(|l| l.strip_prefix("duration=")).unwrap().parse().unwrap();
    assert!(t.contains("codec_name=aac") && t.contains("sample_rate=48000") && (1.8..=2.2).contains(&dur), "{t}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Real ffmpeg with a whisper model: the transcript args work on an audio-only file. UNVERIFIED until run by hand.
#[test]
#[ignore = "needs ffmpeg with whisper, a model and a speech .m4a in RECORDER_TEST_M4A"]
fn whisper_reads_m4a() {
    let src = std::path::PathBuf::from(std::env::var("RECORDER_TEST_M4A").expect("RECORDER_TEST_M4A"));
    let model = recorder::editor::output_ui::model_present(recorder::editor::subtitles::ModelChoice::TinyEn).expect("model");
    let srt = src.with_extension("test.srt");
    let cancel = std::sync::atomic::AtomicBool::new(false);
    recorder::editor::subtitles::transcribe(&src, &model, "auto", false, &srt, &cancel).expect("transcribe");
    assert!(srt.metadata().unwrap().len() > 0);
    let _ = std::fs::remove_file(&srt);
}
