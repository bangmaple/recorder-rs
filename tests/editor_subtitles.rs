//! Needs ffmpeg with the whisper filter, a speech wav and a ggml model:
//! `RECORDER_TEST_SPEECH_WAV=... RECORDER_TEST_WHISPER_MODEL=... cargo test --test editor_subtitles -- --ignored --test-threads=1 --nocapture`.
//! Without both variables the test FAILS, unless `RECORDER_TEST_ALLOW_SKIP=1` (then it prints a note and passes).
//! The CPU is used unless `RECORDER_TEST_WHISPER_GPU=1`.
//! The fixture is the 8-sentence SAPI recording from `docs/research/whisper-trial.md` (`whisper-trial/speech.wav`).
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use recorder::editor::subtitles::transcribe;

/// The text that was spoken in the fixture.
const SPOKEN: &str = "The quick brown fox jumps over the lazy dog. Our weekly project meeting will start at nine thirty tomorrow \
morning in the main conference room. Please bring the quarterly budget report and the updated project timeline. The new \
recording setup captures the screen and the system audio at the same time. We measured the transcription speed on two \
different graphics cards. Subtitles should appear within a few seconds of each spoken sentence. If you have any questions, \
send an email to the project team before Friday afternoon. Thank you for listening to this short test recording.";

fn words(text: &str) -> Vec<String> {
    text.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_string).collect()
}

/// Cue text only: drops cue numbers and timing lines.
fn cue_text(srt: &str) -> String {
    srt.lines().filter(|l| !l.contains("-->") && l.trim().parse::<u32>().is_err()).collect::<Vec<_>>().join(" ")
}

/// How many of the spoken words (with repeats) appear in the transcript, each transcript word used once.
fn matched(spoken: &[String], got: &[String]) -> usize {
    let mut pool: HashMap<&str, usize> = HashMap::new();
    for w in got {
        *pool.entry(w.as_str()).or_default() += 1;
    }
    spoken
        .iter()
        .filter(|w| match pool.get_mut(w.as_str()) {
            Some(n) if *n > 0 => {
                *n -= 1;
                true
            }
            _ => false,
        })
        .count()
}

#[test]
fn word_matching_counts_repeats_once_each() {
    let spoken = words("the cat and the dog");
    assert_eq!(matched(&spoken, &words("The dog, the cat")), 4);
    assert_eq!(matched(&spoken, &words("the")), 1);
    assert_eq!(cue_text("1\n00:00:00,000 --> 00:00:01,000\nHello there\n\n2\n00:00:01,000 --> 00:00:02,000\n9.30\n"), "Hello there  9.30");
}

#[test]
#[ignore]
fn transcribe_fixture_speech() {
    let (Some(wav), Some(model)) = (
        std::env::var_os("RECORDER_TEST_SPEECH_WAV").map(PathBuf::from),
        std::env::var_os("RECORDER_TEST_WHISPER_MODEL").map(PathBuf::from),
    ) else {
        assert!(
            std::env::var("RECORDER_TEST_ALLOW_SKIP").is_ok_and(|v| v == "1"),
            "RECORDER_TEST_SPEECH_WAV / RECORDER_TEST_WHISPER_MODEL not set (set RECORDER_TEST_ALLOW_SKIP=1 to skip)"
        );
        println!("skipped: RECORDER_TEST_SPEECH_WAV / RECORDER_TEST_WHISPER_MODEL not set");
        return;
    };
    let gpu = std::env::var("RECORDER_TEST_WHISPER_GPU").is_ok_and(|v| v == "1");
    let dir = std::env::temp_dir().join(format!("editor_subtitles_it_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    assert!(std::fs::create_dir_all(&dir).is_ok());
    let srt = dir.join("speech.srt");
    let t = std::time::Instant::now();
    let r = transcribe(&wav, &model, "en", gpu, &srt, &AtomicBool::new(false));
    println!("transcribed in {:.2}s (gpu {gpu})", t.elapsed().as_secs_f64());
    assert_eq!(r, Ok(()));
    let text = std::fs::read_to_string(&srt).unwrap_or_default();
    println!("{text}");
    assert!(!text.is_empty(), "SRT is empty");
    assert!(text.lines().any(|l| l.contains("-->")), "no cue timing line in SRT");
    let (spoken, got) = (words(SPOKEN), words(&cue_text(&text)));
    let hit = matched(&spoken, &got);
    println!("matched {hit} of {} spoken words ({:.1} %)", spoken.len(), hit as f64 * 100.0 / spoken.len() as f64);
    assert!(hit * 100 >= spoken.len() * 80, "only {hit} of {} spoken words found in the transcript", spoken.len());
    let _ = std::fs::remove_dir_all(&dir);
}
