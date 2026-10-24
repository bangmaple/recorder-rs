//! Needs ffmpeg and ffprobe on PATH: `cargo test --test editor_export -- --ignored --test-threads=1`.
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use recorder::editor::adjust::Adjustments;
use recorder::editor::export::{export, run_export};
use recorder::editor::probe::probe;
use recorder::editor::project::{Clip, EditProject, Output, SubtitleMode};
use recorder::settings::{Codec, Quality};

fn scratch(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("editor_export_it_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    assert!(std::fs::create_dir_all(&d).is_ok());
    d
}

fn ffmpeg_ok(args: &[&str], out: &Path) {
    match Command::new("ffmpeg").args(["-y", "-hide_banner", "-v", "error"]).args(args).arg(out).status() {
        Ok(s) => assert!(s.success(), "ffmpeg failed generating {out:?}"),
        Err(e) => panic!("ffmpeg not found on PATH or failed to start: {e}"),
    }
}

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}

/// True when some ffmpeg process has `token` on its command line (PowerShell CIM on Windows, pgrep elsewhere).
fn ffmpeg_running_with(token: &str) -> bool {
    let out = if cfg!(windows) {
        let q = format!(
            "@(Get-CimInstance Win32_Process -Filter \"Name='ffmpeg.exe'\" | Where-Object {{ $_.CommandLine -like '*{token}*' }}).Count"
        );
        Command::new("powershell").args(["-NoProfile", "-Command", &q]).output()
    } else {
        Command::new("sh").args(["-c", &format!("pgrep -fc 'ffmpeg.*{token}' || true")]).output()
    };
    match out {
        Ok(o) => String::from_utf8_lossy(&o.stdout).trim().parse::<u32>().map_or_else(|_| panic!("cannot read process list"), |n| n > 0),
        Err(e) => panic!("cannot list processes: {e}"),
    }
}

#[test]
#[ignore = "runs ffmpeg"]
fn export_copy_cut_produces_playable_file() {
    let dir = scratch("copy");
    let src = dir.join("in.mp4");
    ffmpeg_ok(
        &["-f", "lavfi", "-i", "testsrc2=s=320x180:r=25:d=6", "-f", "lavfi", "-i", "sine=frequency=440:d=6", "-c:v", "libx264", "-pix_fmt", "yuv420p", "-g", "25", "-c:a", "aac"],
        &src,
    );
    let info = probe(&src).unwrap_or_else(|e| panic!("probe: {e}"));
    let p = EditProject {
        clips: vec![Clip { path: src.clone(), info, segments: vec![(1.0, 4.0)] }],
        adjust: Adjustments::default(),
        output: Output { fps: None, smooth_fps: false, scale: None, codec: Codec::Hevc, quality: Quality::Balanced, subtitles: SubtitleMode::None },
    };
    let mut seen: Vec<f64> = Vec::new();
    let out = export(&p, &mut |f| seen.push(f), &AtomicBool::new(false)).unwrap_or_else(|e| panic!("export: {e}"));
    assert_eq!(out, dir.join("in_edited.mp4"));
    let got = probe(&out).unwrap_or_else(|e| panic!("probe out: {e}"));
    assert!((got.duration_s - 3.0).abs() < 0.6, "duration {}", got.duration_s);
    assert_eq!(seen.iter().filter(|&&f| f == 1.0).count(), 1, "{seen:?}");
    assert_eq!(seen.last(), Some(&1.0));
    assert!(seen.iter().all(|f| (0.0..=1.0).contains(f)), "{seen:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "runs ffmpeg"]
fn cancel_removes_partial_output() {
    let dir = scratch("cancel");
    // Unique file name doubles as the token for the leftover-process check.
    let name = format!("cancel_{}.mp4", std::process::id());
    let out = dir.join(&name);
    let args = s(&["-n", "-hide_banner", "-f", "lavfi", "-i", "testsrc2=s=1920x1080:r=30:d=120", "-c:v", "libx264", "-preset", "veryslow"])
        .into_iter()
        .chain([out.to_string_lossy().into_owned()])
        .collect();
    let cancel = AtomicBool::new(false);
    let mut calls = 0u32;
    let r = run_export(args, 120.0, &out, &mut |_| {
        calls += 1;
        cancel.store(true, Ordering::SeqCst);
    }, &cancel);
    assert_eq!(r, Err("export cancelled".to_string()));
    assert_eq!(calls, 1, "no progress after cancel is requested");
    assert!(!out.exists(), "partial output left behind");
    // Independent of run_export's own wait(): no ffmpeg anywhere still has our output on its command line.
    assert!(!ffmpeg_running_with(&name), "ffmpeg child still running");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "runs ffmpeg"]
fn failed_export_deletes_partial() {
    let dir = scratch("fail");
    let out = dir.join("fail.mp4");
    let args = s(&["-n", "-hide_banner", "-f", "lavfi", "-i", "testsrc2=s=320x180:r=25:d=2", "-vf", "nosuchfilter", "-c:v", "libx264"])
        .into_iter()
        .chain([out.to_string_lossy().into_owned()])
        .collect();
    let r = run_export(args, 2.0, &out, &mut |_| {}, &AtomicBool::new(false));
    let e = r.err().unwrap_or_else(|| panic!("expected failure"));
    assert!(e.contains("nosuchfilter"), "{e}");
    assert!(!out.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Re-invoked by `hard_killed_parent_leaves_no_ffmpeg` as the doomed parent; does nothing when run on its own.
#[test]
#[ignore = "helper for hard_killed_parent_leaves_no_ffmpeg"]
fn orphan_helper_runs_long_export() {
    let Some(out) = std::env::var_os("EDITOR_ORPHAN_OUT").map(PathBuf::from) else {
        return;
    };
    let args = s(&["-n", "-hide_banner", "-f", "lavfi", "-i", "testsrc2=s=1920x1080:r=30:d=60", "-c:v", "libx264", "-preset", "veryslow"])
        .into_iter()
        .chain([out.to_string_lossy().into_owned()])
        .collect();
    let _ = run_export(args, 60.0, &out, &mut |_| {}, &AtomicBool::new(false));
}

#[test]
#[ignore = "runs ffmpeg"]
fn hard_killed_parent_leaves_no_ffmpeg() {
    let dir = scratch("orphan");
    let name = format!("orphan_{}.mp4", std::process::id());
    let exe = std::env::current_exe().unwrap_or_else(|e| panic!("current_exe: {e}"));
    let mut parent = Command::new(exe)
        .args(["orphan_helper_runs_long_export", "--exact", "--ignored", "--nocapture"])
        .env("EDITOR_ORPHAN_OUT", dir.join(&name))
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap_or_else(|e| panic!("cannot start helper: {e}"));
    let started = Instant::now();
    while !ffmpeg_running_with(&name) {
        assert!(started.elapsed() < Duration::from_secs(30), "helper never started ffmpeg");
        std::thread::sleep(Duration::from_millis(200));
    }
    // TerminateProcess: no destructors, no cancel path; only the kill-on-close job can stop the child now.
    assert!(parent.kill().is_ok(), "cannot kill helper");
    let _ = parent.wait();
    let killed = Instant::now();
    while ffmpeg_running_with(&name) {
        assert!(killed.elapsed() < Duration::from_secs(3), "ffmpeg survived its parent for 3 s");
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = std::fs::remove_dir_all(&dir);
}
