//! Narrate: the voice choices, and a real-ffmpeg run of the external command:
//! `cargo test --locked --test workflow_narrate -- --include-ignored`.

use recorder::workflow::narrate::{espeak_voice, language_of, say_voice};
use recorder::workflow::{plan, Job, Step, StepEntry, Voice};

fn narrate(voice: Voice) -> StepEntry {
    StepEntry::Known(Step::Narrate { voice, command: "tts".into() })
}

#[test]
fn off_by_default_and_video_only() {
    let added: Step = serde_json::from_str(r#"{"type":"narrate"}"#).unwrap();
    assert_eq!(added, Step::Narrate { voice: Voice::Off, command: String::new() });
    assert_eq!(plan(&[narrate(Voice::Off)], false), []);
    assert_eq!(plan(&[narrate(Voice::System)], true), []);
    // after the encode, whatever the list order, and it knows the size limit
    let list = [narrate(Voice::Command), StepEntry::Known(Step::Copy), StepEntry::Known(Step::Shrink { limit_mb: 5 })];
    let jobs = plan(&list, false);
    assert!(matches!(jobs[0], Job::Encode { .. }));
    assert_eq!(jobs[1], Job::Narrate { voice: Voice::Command, command: "tts".into(), limit_mb: Some(5) });
    assert_eq!(jobs[2], Job::Copy);
}

#[test]
fn the_language_follows_the_note_then_the_setting() {
    for (text, setting, want) in [
        ("The button is broken", "auto", "en"),
        ("Le bouton est cassé", "fr", "fr"),
        ("Nút này bị hỏng", "auto", "vi"),
        ("ボタンが壊れた", "auto", "ja"),
        ("按钮坏了", "auto", "zh"),
        ("按钮", "ja", "ja"),
        ("버튼", "en", "ko"),
        ("ปุ่มเสีย", "auto", "th"),
        ("plain words", "ja", "en"),
    ] {
        assert_eq!(language_of(text, setting), want, "{text} {setting}");
    }
}

#[test]
fn a_voice_must_exist_for_the_language() {
    assert_eq!(espeak_voice("zh"), Some("cmn"));
    assert_eq!(espeak_voice("vi"), Some("vi"));
    // espeak-ng cannot read kanji and has no Thai tones
    assert_eq!((espeak_voice("ja"), espeak_voice("th")), (None, None));
    let list = "Alex                en_US    # Hello\nEddy (French (France)) fr_FR    # Salut\nLinh                vi_VN    # Xin chào\n";
    assert_eq!(say_voice(list, "vi").as_deref(), Some("Linh"));
    assert_eq!(say_voice(list, "fr").as_deref(), Some("Eddy (French (France))"));
    assert_eq!(say_voice(list, "ko"), None);
}

#[cfg(unix)]
mod real {
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

    use recorder::editor::probe::{probe, MediaInfo};
    use recorder::transcript;
    use recorder::workflow::runner::{Exec, Run};
    use recorder::workflow::steps::Steps;
    use recorder::workflow::{Job, Meta, Voice};

    struct Deps;

    impl transcript::Deps for Deps {
        fn model(&self) -> Option<(PathBuf, String)> {
            None
        }
        fn probe(&self, v: &Path) -> Result<MediaInfo, String> {
            probe(v)
        }
        fn claim_srt(&self, _v: &Path) -> Result<PathBuf, String> {
            Err("unused".into())
        }
        fn transcribe(&self, _v: &Path, _m: &Path, _l: &str, _g: bool, _s: &Path, _c: &AtomicBool) -> Result<(), String> {
            Err("unused".into())
        }
    }

    fn ffmpeg(args: &[&str], out: &Path) {
        let status = Command::new("ffmpeg").args(["-v", "error", "-y"]).args(args).arg(out).status();
        assert!(status.is_ok_and(|s| s.success()));
    }

    fn audio_streams(p: &Path) -> usize {
        let out = Command::new("ffprobe")
            .args(["-v", "error", "-select_streams", "a", "-show_entries", "stream=index", "-of", "csv=p=0"])
            .arg(p)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).lines().count()
    }

    /// (duration in seconds, default disposition) of every audio stream, in file order.
    fn audio_tracks(p: &Path) -> Vec<(f64, bool)> {
        let out = Command::new("ffprobe")
            .args(["-v", "error", "-select_streams", "a", "-show_streams", "-of", "json"])
            .arg(p)
            .output()
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        json["streams"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| {
                let secs = s["duration"].as_str().unwrap().parse::<f64>().unwrap();
                (secs, s["disposition"]["default"] == 1)
            })
            .collect()
    }

    fn run(d: &Path, media: &Path, note: &str, voice: Voice, command: &str) -> Result<Run, String> {
        let run = Run {
            source: media.into(),
            media: media.into(),
            srt: None,
            meta: Meta { note: note.into(), ..Meta::default() },
            notes: Vec::new(),
            confirmed: true,
        };
        let job = Job::Narrate { voice, command: command.into(), limit_mb: None };
        Steps::new(Arc::new(Deps), Some(d.into())).exec(&job, run, &AtomicBool::new(false), &mut |_| {})
    }

    #[test]
    #[ignore = "needs ffmpeg"]
    fn the_command_gets_the_note_on_stdin_and_the_copy_keeps_the_recorded_audio() {
        use std::os::unix::fs::PermissionsExt;
        let d = std::env::temp_dir().join(format!("workflow_narrate_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let tone = d.join("tone.wav");
        ffmpeg(&["-f", "lavfi", "-i", "sine=f=300:d=1"], &tone);
        let src = d.join("it's a: test.mp4");
        let video = ["-f", "lavfi", "-i", "testsrc2=s=160x120:r=30:d=2", "-f", "lavfi", "-i", "sine=d=2", "-c:a", "aac"];
        ffmpeg(&video, &src);
        let silent = d.join("silent.mp4");
        ffmpeg(&["-f", "lavfi", "-i", "testsrc2=s=160x120:r=30:d=2"], &silent);
        // a space and a quote: the path is one program, never a shell line
        let program = d.join("my 'tts'.sh");
        let script = format!("#!/bin/sh\ncat > '{0}/said'\ncp '{0}/tone.wav' \"$1\"\n", d.display());
        std::fs::write(&program, script).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let program = program.to_str().unwrap();
        let before = std::fs::read(&src).unwrap();

        let note = "say \"$(touch pwned)\" ; ' [v]";
        let made = run(&d, &src, note, Voice::Command, program).unwrap();
        assert_eq!(made.media, d.join("it's a: test_narrated.mp4"));
        assert_eq!(std::fs::read_to_string(d.join("said")).unwrap(), note);
        assert_eq!(audio_streams(&made.media), 2, "a track of its own, never mixed");
        // the narration (1 s tone) is the first audio track and the default; the recording (2 s) follows, not default
        let tracks = audio_tracks(&made.media);
        assert_eq!(tracks.len(), 2);
        assert!((tracks[0].0 - 1.0).abs() < 0.2 && tracks[0].1, "narration first and default: {tracks:?}");
        assert!((tracks[1].0 - 2.0).abs() < 0.2 && !tracks[1].1, "recording second, not default: {tracks:?}");
        assert_eq!(std::fs::read(&src).unwrap(), before, "the original was changed");
        let made = run(&d, &silent, "hello", Voice::Command, program).unwrap();
        assert_eq!(audio_streams(&made.media), 1);

        // nothing to say: the video stays as it is
        let none = run(&d, &silent, "  ", Voice::Command, program).unwrap();
        assert_eq!((none.media, none.notes.len()), (silent.clone(), 1));
        assert!(run(&d, &silent, "hello", Voice::Command, "  ").is_err());
        assert!(run(&d, &silent, "hello", Voice::Command, "/bin/false").is_err());
        assert!(run(&d, &silent, "hello", Voice::Command, "/bin/true").is_err(), "no sound was written");
        // espeak-ng has no Japanese voice, installed or not
        if cfg!(target_os = "linux") {
            let err = run(&d, &silent, "こんにちは", Voice::System, "").unwrap_err();
            assert!(err.contains("ja"), "{err}");
            if Command::new("espeak-ng").arg("--version").output().is_ok() {
                let made = run(&d, &silent, "Xin chào các bạn", Voice::System, "").unwrap();
                assert_eq!(audio_streams(&made.media), 1);
            }
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}
