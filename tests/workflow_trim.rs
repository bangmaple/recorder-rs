//! Real-ffmpeg check of Trim idle: `cargo test --locked --test workflow_trim -- --ignored --test-threads=1`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;

use recorder::editor::probe::probe;
use recorder::workflow::trim::trim;

fn ffmpeg(args: &[&str], out: &Path) {
    let status = Command::new("ffmpeg").args(["-v", "error", "-y"]).args(args).arg(out).status();
    assert!(status.is_ok_and(|s| s.success()), "ffmpeg could not make {}", out.display());
}

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("workflow_trim_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    assert!(std::fs::create_dir_all(&d).is_ok());
    d
}

/// 5 s motion with a tone, 20 s still and silent, 5 s motion with a tone.
#[test]
#[ignore = "needs ffmpeg"]
fn a_still_silent_middle_is_shortened() {
    let d = temp_dir("middle");
    let src = d.join("it's a: test.mp4");
    ffmpeg(
        &[
            "-f", "lavfi", "-i", "testsrc2=s=320x240:r=30:d=5",
            "-f", "lavfi", "-i", "color=c=gray:s=320x240:r=30:d=20",
            "-f", "lavfi", "-i", "testsrc2=s=320x240:r=30:d=5",
            "-f", "lavfi", "-i", "sine=f=440:r=48000:d=5",
            "-f", "lavfi", "-i", "anullsrc=r=48000:cl=mono:d=20",
            "-f", "lavfi", "-i", "sine=f=440:r=48000:d=5",
            "-filter_complex", "[0:v][3:a][1:v][4:a][2:v][5:a]concat=n=3:v=1:a=1[v][a]",
            "-map", "[v]", "-map", "[a]", "-c:v", "libx264", "-c:a", "aac",
        ],
        &src,
    );
    let before = std::fs::read(&src).unwrap_or_default();

    let mut last = 0.0;
    let out = trim(&src, 3.0, None, &mut |p| last = p, &AtomicBool::new(false));

    let out = out.ok().flatten().unwrap_or_default();
    assert_eq!(out, d.join("it's a: test_trimmed.mp4"));
    let info = probe(&out);
    let secs = info.as_ref().map(|i| i.duration_s).unwrap_or_default();
    assert!((secs - 13.0).abs() <= 1.0, "13 s expected, got {secs} ({info:?})");
    assert!(info.is_ok_and(|i| i.acodec.is_some() && (i.width, i.height) == (320, 240)));
    assert!(last > 0.0, "progress was not reported");
    assert_eq!(std::fs::read(&src).unwrap_or_default(), before, "the original was changed");
    let _ = std::fs::remove_dir_all(&d);
}

/// Shorter than any idle stretch, without sound, or without a picture: nothing to do, not an ffmpeg graph error.
#[test]
#[ignore = "needs ffmpeg"]
fn nothing_to_trim_is_not_an_error() {
    let d = temp_dir("nothing");
    let short = d.join("short.mp4");
    ffmpeg(&["-f", "lavfi", "-i", "color=c=gray:s=320x240:r=30:d=2", "-c:v", "libx264"], &short);
    let moving = d.join("moving.mp4");
    ffmpeg(&["-f", "lavfi", "-i", "testsrc2=s=320x240:r=30:d=12", "-c:v", "libx264"], &moving);
    let sound = d.join("sound.m4a");
    ffmpeg(&["-f", "lavfi", "-i", "anullsrc=r=48000:cl=mono:d=12", "-c:a", "aac"], &sound);
    for src in [short, moving, sound] {
        assert_eq!(trim(&src, 3.0, None, &mut |_| {}, &AtomicBool::new(false)), Ok(None), "{}", src.display());
    }
    assert_eq!(std::fs::read_dir(&d).map(|r| r.count()).unwrap_or(0), 3, "no file was added");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
#[ignore = "needs ffmpeg"]
fn a_still_video_without_sound_is_cut_and_cancel_leaves_nothing() {
    let d = temp_dir("cancel");
    let src = d.join("still.mp4");
    ffmpeg(&["-f", "lavfi", "-i", "color=c=gray:s=320x240:r=30:d=30", "-c:v", "libx264"], &src);
    let r = trim(&src, 3.0, None, &mut |_| {}, &AtomicBool::new(true));
    assert_eq!(r, Err("cancelled".to_string()));
    assert_eq!(std::fs::read_dir(&d).map(|r| r.count()).unwrap_or(0), 1, "no file was added");
    // the same file, not cancelled: without sound stillness alone is idle
    let out = trim(&src, 3.0, None, &mut |_| {}, &AtomicBool::new(false)).ok().flatten().unwrap_or_default();
    let secs = probe(&out).map(|i| i.duration_s).unwrap_or_default();
    assert!((secs - 3.0).abs() <= 1.0, "3 s expected, got {secs}");
    let _ = std::fs::remove_dir_all(&d);
}
