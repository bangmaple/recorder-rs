//! Needs ffmpeg with the whisper filter, a speech wav and a ggml model:
//! `RECORDER_TEST_SPEECH_WAV=... RECORDER_TEST_WHISPER_MODEL=... cargo test --test editor_subtitles -- --ignored --test-threads=1 --nocapture`.
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use recorder::editor::subtitles::transcribe;

#[test]
#[ignore]
fn transcribe_fixture_speech() {
    let (Some(wav), Some(model)) = (
        std::env::var_os("RECORDER_TEST_SPEECH_WAV").map(PathBuf::from),
        std::env::var_os("RECORDER_TEST_WHISPER_MODEL").map(PathBuf::from),
    ) else {
        println!("skipped: RECORDER_TEST_SPEECH_WAV / RECORDER_TEST_WHISPER_MODEL not set");
        return;
    };
    let dir = std::env::temp_dir().join(format!("editor_subtitles_it_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    assert!(std::fs::create_dir_all(&dir).is_ok());
    let srt = dir.join("speech.srt");
    let t = std::time::Instant::now();
    let r = transcribe(&wav, &model, "en", true, &srt, &AtomicBool::new(false));
    println!("transcribed in {:.2}s", t.elapsed().as_secs_f64());
    assert_eq!(r, Ok(()));
    let text = std::fs::read_to_string(&srt).unwrap_or_default();
    println!("{text}");
    assert!(!text.is_empty(), "SRT is empty");
    assert!(text.lines().any(|l| l.contains("-->")), "no cue timing line in SRT");
    let _ = std::fs::remove_dir_all(&dir);
}
