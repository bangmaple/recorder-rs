//! Needs ffmpeg and ffprobe on PATH: `cargo test --test editor_export -- --ignored --test-threads=1`.
mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use recorder::editor::adjust::Adjustments;
use recorder::editor::export::{export, export_report_fallback, run_export};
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

/// A slow H.264 encode (libx264 veryslow) so a cancel or a kill lands mid-run; libopenh264 has no preset and is slow
/// enough on a 1080p testsrc2 for the same.
fn slow_enc() -> Vec<String> {
    let a = common::h264_args();
    if a[1] == "libx264" { s(&["-c:v", "libx264", "-preset", "veryslow"]) } else { s(&a) }
}

/// True when some ffmpeg process has `token` on its command line (PowerShell CIM on Windows, pgrep elsewhere).
fn ffmpeg_running_with(token: &str) -> bool {
    let out = if cfg!(windows) {
        let q = format!(
            "@(Get-CimInstance Win32_Process -Filter \"Name='ffmpeg.exe'\" | Where-Object {{ $_.CommandLine -like '*{token}*' }}).Count"
        );
        Command::new("powershell").args(["-NoProfile", "-Command", &q]).output()
    } else {
        // no shell and no `-c` (macOS pgrep has none): one line per match; pgrep never lists itself
        Command::new("pgrep").args(["-f", &format!("ffmpeg.*{token}")]).output()
    };
    match out {
        // pgrep exits 1 when nothing matches
        Ok(o) if !cfg!(windows) && matches!(o.status.code(), Some(0 | 1)) => !o.stdout.is_empty(),
        Ok(o) if cfg!(windows) => String::from_utf8_lossy(&o.stdout).trim().parse::<u32>().map_or_else(|_| panic!("cannot read process list"), |n| n > 0),
        Ok(o) => panic!("cannot read process list: {}", String::from_utf8_lossy(&o.stderr)),
        Err(e) => panic!("cannot list processes: {e}"),
    }
}

#[test]
#[ignore = "runs ffmpeg"]
fn export_copy_cut_produces_playable_file() {
    let dir = scratch("copy");
    let src = dir.join("in.mp4");
    let mut args = vec!["-f", "lavfi", "-i", "testsrc2=s=320x180:r=25:d=6", "-f", "lavfi", "-i", "sine=frequency=440:d=6"];
    args.extend(common::h264_args());
    args.extend(["-pix_fmt", "yuv420p", "-g", "25", "-c:a", "aac"]);
    ffmpeg_ok(&args, &src);
    let info = probe(&src).unwrap_or_else(|e| panic!("probe: {e}"));
    let p = EditProject {
        clips: vec![Clip { path: src.clone(), info, segments: vec![(1.0, 4.0)] }],
        adjust: Adjustments::default(),
        output: Output { fps: None, smooth_fps: false, scale: None, codec: common::default_codec(), codec_auto: false, opus: false, quality: Quality::Balanced, subtitles: SubtitleMode::None },
    };
    let mut seen: Vec<f64> = Vec::new();
    let out = export(&p, &mut |f| seen.push(f), &AtomicBool::new(false)).unwrap_or_else(|e| panic!("export: {e}"));
    assert_eq!(out, dir.join("in_edited.mp4"));
    assert_eq!(file_names(&dir), ["in.mp4", "in_edited.mp4"], "no .part.mp4 may be left after a finished export");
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
    let args = s(&["-n", "-hide_banner", "-f", "lavfi", "-i", "testsrc2=s=1920x1080:r=30:d=120"])
        .into_iter()
        .chain(slow_enc())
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
    let args = s(&["-n", "-hide_banner", "-f", "lavfi", "-i", "testsrc2=s=320x180:r=25:d=2", "-vf", "nosuchfilter"])
        .into_iter()
        .chain(s(&common::h264_args()))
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
    let args = s(&["-n", "-hide_banner", "-f", "lavfi", "-i", "testsrc2=s=1920x1080:r=30:d=60"])
        .into_iter()
        .chain(slow_enc())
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
        // off Windows ffmpeg gets SIGTERM and first flushes its encoder, seconds on a loaded machine; left alone, this
        // export runs for far longer than the limit
        assert!(killed.elapsed() < Duration::from_secs(15), "ffmpeg survived its parent for 15 s");
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

fn file_names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default();
    v.sort();
    v
}

fn make_source(dir: &Path, name: &str, secs: u32) -> PathBuf {
    let src = dir.join(name);
    let v = format!("testsrc2=s=1280x720:r=25:d={secs}");
    let mut args = vec!["-f", "lavfi", "-i", v.as_str()];
    args.extend(common::h264_args());
    args.extend(["-pix_fmt", "yuv420p", "-g", "25"]);
    ffmpeg_ok(&args, &src);
    src
}

fn project_for(src: &Path, segments: Vec<(f64, f64)>, adjust: Adjustments) -> EditProject {
    let info = probe(src).unwrap_or_else(|e| panic!("probe: {e}"));
    EditProject {
        clips: vec![Clip { path: src.to_path_buf(), info, segments }],
        adjust,
        output: Output { fps: None, smooth_fps: false, scale: None, codec: Codec::H264, codec_auto: false, opus: false, quality: Quality::Balanced, subtitles: SubtitleMode::None },
    }
}

#[test]
#[ignore = "runs ffmpeg"]
fn concurrent_exports_get_distinct_valid_outputs() {
    let dir = scratch("concurrent");
    let src = make_source(&dir, "in.mp4", 4);
    let p = project_for(&src, vec![(0.0, 2.0)], Adjustments::default());
    let outs: Vec<Result<PathBuf, String>> = std::thread::scope(|s| {
        let hs: Vec<_> = (0..3).map(|_| s.spawn(|| export(&p, &mut |_| {}, &AtomicBool::new(false)))).collect();
        hs.into_iter().map(|h| h.join().unwrap_or_else(|_| Err("thread panicked".into()))).collect()
    });
    let paths: Vec<PathBuf> = outs.into_iter().map(|r| r.unwrap_or_else(|e| panic!("export: {e}"))).collect();
    let mut uniq = paths.clone();
    uniq.sort();
    uniq.dedup();
    assert_eq!(uniq.len(), 3, "{paths:?}");
    for o in &paths {
        assert!(probe(o).is_ok_and(|i| i.duration_s > 1.0), "{o:?} is not a playable file");
    }
    assert_eq!(file_names(&dir).len(), 4, "{:?}", file_names(&dir));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "runs ffmpeg"]
fn failed_and_cancelled_exports_leave_only_the_source() {
    let dir = scratch("nofiles");
    // Not media at all: validate passes (the info is fake) and ffmpeg fails.
    let bad = dir.join("bad.mp4");
    assert!(std::fs::write(&bad, b"this is not a video").is_ok());
    let good = make_source(&dir, "good.mp4", 2);
    let mut p = project_for(&good, vec![], Adjustments { brightness: 10, ..Adjustments::default() });
    p.clips[0].path = bad.clone();
    let e = export(&p, &mut |_| {}, &AtomicBool::new(false)).err().unwrap_or_default();
    assert!(e.contains("ffmpeg exited"), "{e}");
    assert_eq!(file_names(&dir), ["bad.mp4", "good.mp4"], "failed export left files behind");

    let p = project_for(&good, vec![], Adjustments { brightness: 10, ..Adjustments::default() });
    let r = export(&p, &mut |_| {}, &AtomicBool::new(true));
    assert_eq!(r, Err("export cancelled".to_string()));
    assert_eq!(file_names(&dir), ["bad.mp4", "good.mp4"], "cancelled export left files behind");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "runs ffmpeg"]
fn the_encoder_fallback_note_is_carried_by_the_export_result() {
    use recorder::engine::ffmpeg_args::Encoder;
    let dir = scratch("encnote");
    let src = make_source(&dir, "in.mp4", 2);
    let p = project_for(&src, vec![], Adjustments { brightness: 10, ..Adjustments::default() });
    let run = |note| export_report_fallback(&p, &|_| (Encoder::Software, note), None, &mut |_| {}, &AtomicBool::new(false)).map(|e| e.note);
    assert_eq!(run(Some("fallback")), Ok(Some("fallback")));
    assert_eq!(run(None), Ok(None));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Doomed parent for `hard_killed_export_leaves_a_part_file_not_a_final_one`.
#[test]
#[ignore = "helper for hard_killed_export_leaves_a_part_file_not_a_final_one"]
fn orphan_helper_exports_project() {
    let Some(src) = std::env::var_os("EDITOR_ORPHAN_SRC").map(PathBuf::from) else {
        return;
    };
    let p = project_for(&src, vec![], Adjustments { brightness: 10, ..Adjustments::default() });
    let _ = export(&p, &mut |_| {}, &AtomicBool::new(false));
}

#[test]
#[ignore = "runs ffmpeg"]
fn hard_killed_export_leaves_a_part_file_not_a_final_one() {
    let dir = scratch("killed_export");
    let name = format!("killexp_{}.mp4", std::process::id());
    let src = make_source(&dir, &name, 60);
    let token = format!("{}_edited.part", name.trim_end_matches(".mp4"));
    let exe = std::env::current_exe().unwrap_or_else(|e| panic!("current_exe: {e}"));
    let mut parent = Command::new(exe)
        .args(["orphan_helper_exports_project", "--exact", "--ignored", "--nocapture"])
        .env("EDITOR_ORPHAN_SRC", &src)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap_or_else(|e| panic!("cannot start helper: {e}"));
    let started = Instant::now();
    while !ffmpeg_running_with(&token) {
        assert!(started.elapsed() < Duration::from_secs(30), "helper never started ffmpeg");
        std::thread::sleep(Duration::from_millis(200));
    }
    assert!(parent.kill().is_ok(), "cannot kill helper");
    let _ = parent.wait();
    let killed = Instant::now();
    while ffmpeg_running_with(&token) {
        assert!(killed.elapsed() < Duration::from_secs(3), "ffmpeg survived its parent for 3 s");
        std::thread::sleep(Duration::from_millis(100));
    }
    let names = file_names(&dir);
    let stem = name.trim_end_matches(".mp4");
    assert!(!names.contains(&format!("{stem}_edited.mp4")), "a final file exists after a hard kill: {names:?}");
    assert!(names.contains(&format!("{stem}_edited.part.mp4")), "expected the part file: {names:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- subtitles in the export (real ffmpeg) ---------------------------------------------------------------------

const CUE: &str = "1\n00:00:00,000 --> 00:00:03,000\nHello subtitles\n";

/// `(codec_type, codec_name, language)` of every stream, from ffprobe.
fn streams(path: &Path) -> Vec<(String, String, String)> {
    let o = Command::new("ffprobe")
        .args(["-v", "error", "-show_entries", "stream=codec_type,codec_name:stream_tags=language", "-of", "json"])
        .arg(path)
        .output()
        .unwrap_or_else(|e| panic!("ffprobe not found on PATH or failed to start: {e}"));
    assert!(o.status.success(), "ffprobe failed: {}", String::from_utf8_lossy(&o.stderr));
    let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap_or_default();
    let field = |s: &serde_json::Value, k: &str| s.get(k).and_then(|v| v.as_str()).unwrap_or_default().to_string();
    j.get("streams")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().map(|s| (field(s, "codec_type"), field(s, "codec_name"), s.get("tags").map(|t| field(t, "language")).unwrap_or_default())).collect())
        .unwrap_or_default()
}

fn subtitle_streams(path: &Path) -> Vec<(String, String, String)> {
    streams(path).into_iter().filter(|s| s.0 == "subtitle").collect()
}

fn with_embed(mut p: EditProject, srt: &Path) -> EditProject {
    p.output.subtitles = SubtitleMode::embed(srt);
    p
}

#[test]
#[ignore = "runs ffmpeg"]
fn copy_embed_adds_one_subtitle_track_and_leaves_the_sources_own_alone() {
    let dir = scratch("embed_copy");
    let srt = dir.join("ours.srt");
    assert!(std::fs::write(&srt, CUE).is_ok());
    // A source that already carries a French subtitle track.
    let theirs = dir.join("theirs.srt");
    assert!(std::fs::write(&theirs, "1\n00:00:00,000 --> 00:00:03,000\nBonjour\n").is_ok());
    let src = dir.join("in.mp4");
    let ok = Command::new("ffmpeg")
        .args(["-y", "-hide_banner", "-v", "error", "-f", "lavfi", "-i", "testsrc2=s=320x180:r=25:d=4", "-f", "lavfi", "-i", "sine=frequency=440:d=4", "-i"])
        .arg(&theirs)
        .args(["-map", "0:v", "-map", "1:a", "-map", "2:0"])
        .args(common::h264_args())
        .args(["-g", "25", "-pix_fmt", "yuv420p", "-c:a", "aac", "-c:s", "mov_text"])
        .args(["-metadata:s:s:0", "language=fra"])
        .arg(&src)
        .status()
        .is_ok_and(|s| s.success());
    assert!(ok, "ffmpeg failed generating the source with its own subtitle track");
    assert_eq!(subtitle_streams(&src).len(), 1);

    let p = with_embed(project_for(&src, vec![], Adjustments::default()), &srt);
    assert_eq!(recorder::editor::project::export_kind(&p), recorder::editor::project::ExportKind::Copy);
    let out = export(&p, &mut |_| {}, &AtomicBool::new(false)).unwrap_or_else(|e| panic!("export: {e}"));
    let subs = subtitle_streams(&out);
    println!("copy + embed: subtitle streams {subs:?}, all streams {:?}", streams(&out));
    assert_eq!(subs, [("subtitle".to_string(), "mov_text".to_string(), "eng".to_string())]);
    assert!(streams(&out).iter().any(|s| s.0 == "audio"), "audio was dropped");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "runs ffmpeg"]
fn reencode_embed_adds_a_subtitle_track() {
    let dir = scratch("embed_reencode");
    let srt = dir.join("ours.srt");
    assert!(std::fs::write(&srt, CUE).is_ok());
    let src = make_source(&dir, "in.mp4", 3);
    let p = with_embed(project_for(&src, vec![], Adjustments { brightness: 10, ..Adjustments::default() }), &srt);
    assert_eq!(recorder::editor::project::export_kind(&p), recorder::editor::project::ExportKind::Reencode);
    let out = export(&p, &mut |_| {}, &AtomicBool::new(false)).unwrap_or_else(|e| panic!("export: {e}"));
    let subs = subtitle_streams(&out);
    println!("re-encode + embed: {:?}", streams(&out));
    assert_eq!(subs, [("subtitle".to_string(), "mov_text".to_string(), "eng".to_string())]);
    assert!(streams(&out).iter().any(|s| s.0 == "video"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Raw gray pixels of the frame at `t`.
fn gray_frame(path: &Path, t: f64) -> Vec<u8> {
    let o = Command::new("ffmpeg")
        .args(["-v", "error", "-ss", &format!("{t:.3}"), "-i"])
        .arg(path)
        .args(["-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "gray", "-"])
        .output()
        .unwrap_or_else(|e| panic!("ffmpeg not found on PATH or failed to start: {e}"));
    assert!(o.status.success() && !o.stdout.is_empty(), "no frame from {path:?}");
    o.stdout
}

#[test]
#[ignore = "runs ffmpeg"]
fn burn_draws_the_text_into_the_frame() {
    let dir = scratch("burn");
    let srt = dir.join("ours.srt");
    assert!(std::fs::write(&srt, CUE).is_ok());
    let src = make_source(&dir, "in.mp4", 3);
    let plain = export(&project_for(&src, vec![], Adjustments { brightness: 1, ..Adjustments::default() }), &mut |_| {}, &AtomicBool::new(false))
        .unwrap_or_else(|e| panic!("export plain: {e}"));
    let mut p = project_for(&src, vec![], Adjustments { brightness: 1, ..Adjustments::default() });
    p.output.subtitles = SubtitleMode::Burn(srt);
    let burned = export(&p, &mut |_| {}, &AtomicBool::new(false)).unwrap_or_else(|e| panic!("export burn: {e}"));
    let (a, b) = (gray_frame(&plain, 0.5), gray_frame(&burned, 0.5));
    assert_eq!(a.len(), b.len());
    let differing = a.iter().zip(&b).filter(|(x, y)| x.abs_diff(**y) > 40).count();
    println!("burn: {differing} of {} pixels differ strongly from the unburned export", a.len());
    assert!(differing > 500, "no text was drawn: only {differing} pixels differ");
    assert!(subtitle_streams(&burned).is_empty(), "burn must not add a track");
    let _ = std::fs::remove_dir_all(&dir);
}
