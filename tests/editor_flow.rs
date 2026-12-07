//! The export flow of the Editor page on real ffmpeg (software encoders only: no GPU is needed or used).
//! Needs ffmpeg and ffprobe on PATH: `cargo test --test editor_flow -- --ignored --test-threads=1`.
mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use common::{gen, scratch, Spec};
use recorder::editor::export::Exported;
use recorder::editor::flow::{run_export_flow, FlowResult, Real, Snapshot, Steps};
use recorder::editor::probe::{probe, MediaInfo};
use recorder::editor::project::EditProject;
use recorder::editor::session::{Session, SubtitleChoice};
use recorder::editor::subtitles::ModelChoice;
use recorder::settings::Codec;

fn session_of(path: &Path) -> Session {
    let info = probe(path).unwrap_or_else(|e| panic!("probe {path:?}: {e}"));
    let mut s = Session::open(path.to_path_buf(), info).unwrap_or_else(|e| panic!("{e}"));
    s.codec = Codec::H264; // every ffmpeg has a software H.264 encoder (libx264 or libopenh264)
    s
}

fn flow(s: &Session, steps: &dyn Steps, cancel: &AtomicBool, progress: &mut dyn FnMut(f64)) -> Result<FlowResult, String> {
    let snap = Snapshot::of(s, None).unwrap_or_else(|e| panic!("{e}"));
    run_export_flow(&snap, Path::new("no-models-here"), steps, cancel, progress, &mut |_| {})
}

fn pix_fmt_of(path: &Path) -> String {
    probe(path).unwrap_or_else(|e| panic!("probe {path:?}: {e}")).pix_fmt
}

fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir).map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default();
    v.sort();
    v
}

#[test]
#[ignore = "runs ffmpeg"]
fn export_flow_whole_clip_copy() {
    let dir = scratch("flow_copy");
    let src = gen(&dir, "in.mp4", Spec::new(320, 180, 25, 3));
    let s = session_of(&src);
    let mut progress = Vec::new();
    let r = flow(&s, &Real::software_only(), &AtomicBool::new(false), &mut |p| progress.push(p)).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(r.video, dir.join("in_edited.mp4"));
    assert!(r.srt.is_none() && r.leftover_part.is_none() && r.notes.is_empty());
    let got = probe(&r.video).unwrap_or_else(|e| panic!("{e}"));
    assert!((got.duration_s - 3.0).abs() < 0.3, "{}", got.duration_s);
    assert_eq!((got.vcodec.as_str(), got.pix_fmt.as_str()), ("h264", "yuv420p"), "no changes: the stream is copied, not re-encoded");
    assert_eq!(progress.last(), Some(&1.0));
    assert_eq!(names(&dir), ["in.mp4", "in_edited.mp4"]);
}

#[test]
#[ignore = "runs ffmpeg"]
fn export_flow_cut_and_adjust_reencodes() {
    let dir = scratch("flow_cut");
    let src = gen(&dir, "in.mp4", Spec::new(320, 180, 25, 6));
    let mut s = session_of(&src);
    s.set_playhead(2.0);
    assert_eq!(s.split_at_playhead(), Ok(()));
    s.set_playhead(4.0);
    assert_eq!(s.split_at_playhead(), Ok(()));
    assert_eq!(s.remove_segment(1), Ok(())); // 2..4 s gone: 4 s are kept
    s.adjust.brightness = 20;
    let r = flow(&s, &Real::software_only(), &AtomicBool::new(false), &mut |_| {}).unwrap_or_else(|e| panic!("{e}"));
    let got = probe(&r.video).unwrap_or_else(|e| panic!("{e}"));
    assert!((got.duration_s - 4.0).abs() < 0.3, "kept length 4 s, got {}", got.duration_s);
    assert_eq!((got.vcodec.as_str(), got.pix_fmt.as_str()), ("h264", "yuv420p"));
    assert_eq!(names(&dir), ["in.mp4", "in_edited.mp4"], "no .part.mp4 left");
}

#[test]
#[ignore = "runs ffmpeg"]
fn export_never_touches_the_source() {
    for readonly in [false, true] {
        let dir = scratch(&format!("flow_source_{readonly}"));
        let src = gen(&dir, "in.mp4", Spec::new(320, 180, 25, 3));
        let before: (Vec<u8>, SystemTime) = (std::fs::read(&src).unwrap_or_default(), std::fs::metadata(&src).and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH));
        if readonly {
            let mut perm = std::fs::metadata(&src).unwrap_or_else(|e| panic!("{e}")).permissions();
            perm.set_readonly(true);
            assert!(std::fs::set_permissions(&src, perm).is_ok());
        }
        let mut s = session_of(&src);
        s.adjust.contrast = 10; // a re-encode as well as the copy path below
        for reencode in [true, false] {
            if !reencode {
                s.adjust.contrast = 0;
            }
            let r = flow(&s, &Real::software_only(), &AtomicBool::new(false), &mut |_| {}).unwrap_or_else(|e| panic!("readonly {readonly}: {e}"));
            assert_ne!(r.video, src, "the output is a new file");
            assert!(r.video.exists());
            let after: (Vec<u8>, SystemTime) = (std::fs::read(&src).unwrap_or_default(), std::fs::metadata(&src).and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH));
            assert!(after == before, "readonly {readonly}, reencode {reencode}: the source was changed");
        }
        assert_eq!(names(&dir), ["in.mp4", "in_edited.mp4", "in_edited_2.mp4"], "a second export takes a new name, never the first one's");
        if readonly {
            let mut perm = std::fs::metadata(&src).unwrap_or_else(|e| panic!("{e}")).permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            perm.set_readonly(false);
            let _ = std::fs::set_permissions(&src, perm);
        }
    }
}

#[test]
#[ignore = "runs ffmpeg"]
fn a_source_deleted_after_opening_is_a_readable_error() {
    let dir = scratch("flow_deleted");
    let src = gen(&dir, "in.mp4", Spec::new(320, 180, 25, 2));
    let s = session_of(&src);
    assert!(std::fs::remove_file(&src).is_ok());
    let e = flow(&s, &Real::software_only(), &AtomicBool::new(false), &mut |_| {}).err().unwrap_or_default();
    assert!(e.starts_with("The source video is missing: ") && e.contains("in.mp4"), "{e}");
    assert!(names(&dir).is_empty(), "{:?}", names(&dir));
}

#[test]
#[ignore = "runs ffmpeg"]
fn cancel_stops_flow_and_leaves_no_part_files() {
    let dir = scratch("flow_cancel");
    // long enough that the encode is still running when the first progress report asks to stop
    let src = gen(&dir, "in.mp4", Spec::new(1280, 720, 30, 90));
    let mut s = session_of(&src);
    s.adjust.exposure = 30;
    let cancel = AtomicBool::new(false);
    let mut calls = 0u32;
    let started = Instant::now();
    let r = flow(&s, &Real::software_only(), &cancel, &mut |_| {
        calls += 1;
        cancel.store(true, Ordering::SeqCst);
    });
    assert_eq!(r, Err("export cancelled".to_string()));
    assert_eq!(calls, 1, "no progress after the cancel");
    assert!(started.elapsed() < Duration::from_secs(60));
    assert_eq!(names(&dir), ["in.mp4"], "a .part.mp4 or a half file is left");
}

/// Real export and probe, but the transcript is a canned two-line SRT (no whisper model is needed).
struct CannedTranscript(Real);

impl Steps for CannedTranscript {
    fn export(&self, p: &EditProject, fallback: Option<&Path>, on_progress: &mut dyn FnMut(f64), cancel: &AtomicBool) -> Result<Exported, String> {
        self.0.export(p, fallback, on_progress, cancel)
    }

    fn transcribe(&self, video: &Path, _model: &Path, _language: &str, _use_gpu: bool, srt: &Path, _cancel: &AtomicBool) -> Result<(), String> {
        assert!(video.exists(), "the transcript must be made from the finished export");
        std::fs::write(srt, "1\n00:00:00,200 --> 00:00:01,200\nHello there\n\n2\n00:00:01,500 --> 00:00:02,500\nSecond line\n").map_err(|e| e.to_string())
    }

    fn claim_srt(&self, video: &Path) -> Result<PathBuf, String> {
        self.0.claim_srt(video)
    }

    fn probe(&self, path: &Path) -> Result<MediaInfo, String> {
        self.0.probe(path)
    }
}

fn streams(path: &Path) -> String {
    let o = Command::new("ffprobe").args(["-v", "error", "-show_entries", "stream=codec_type,codec_name", "-of", "csv=p=0"]).arg(path).output().unwrap_or_else(|e| panic!("ffprobe: {e}"));
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[test]
#[ignore = "runs ffmpeg"]
fn subtitles_second_pass_on_a_cut_export_embeds_and_burns() {
    // a model file the flow accepts (zero filled; the canned transcript never reads it)
    let models = scratch("flow_models");
    let f = std::fs::File::create(models.join(ModelChoice::TinyEn.file_name())).unwrap_or_else(|e| panic!("{e}"));
    f.set_len(ModelChoice::TinyEn.bytes()).unwrap_or_else(|e| panic!("{e}"));
    for choice in [SubtitleChoice::Embed, SubtitleChoice::Burn, SubtitleChoice::Sidecar] {
        let dir = scratch(&format!("flow_subs_{choice:?}"));
        let src = gen(&dir, "in.mp4", Spec::new(320, 180, 25, 5));
        let mut s = session_of(&src);
        s.set_playhead(3.0);
        assert_eq!(s.split_at_playhead(), Ok(()));
        assert_eq!(s.remove_segment(1), Ok(())); // cut: the engine alone would refuse subtitles here
        s.subtitles_after_export = Some(choice);
        let snap = Snapshot::of(&s, None).unwrap_or_else(|e| panic!("{e}"));
        let r = run_export_flow(&snap, &models, &CannedTranscript(Real::software_only()), &AtomicBool::new(false), &mut |_| {}, &mut |_| {}).unwrap_or_else(|e| panic!("{choice:?}: {e}"));
        let srt: PathBuf = dir.join("in_edited.srt");
        assert_eq!(r.srt.as_deref(), Some(srt.as_path()));
        assert!(srt.exists());
        match choice {
            SubtitleChoice::Sidecar => {
                assert_eq!(r.video, dir.join("in_edited.mp4"));
                assert!(r.notes.is_empty());
                assert!(!streams(&r.video).contains("subrip") && !streams(&r.video).contains("mov_text"));
            }
            _ => {
                assert_eq!(r.video, dir.join("in_edited_edited.mp4"), "{:?}", r.notes);
                assert_eq!(r.notes, ["Kept the version without subtitles: in_edited.mp4"]);
                assert!(dir.join("in_edited.mp4").exists(), "the version without subtitles is kept");
                let got = probe(&r.video).unwrap_or_else(|e| panic!("{e}"));
                assert!((got.duration_s - 3.0).abs() < 0.4, "{}", got.duration_s);
                assert_eq!(pix_fmt_of(&r.video), "yuv420p");
                if choice == SubtitleChoice::Embed {
                    assert!(streams(&r.video).contains("mov_text"), "{}", streams(&r.video));
                }
            }
        }
        assert!(!names(&dir).iter().any(|n| n.ends_with(".part.mp4")), "{:?}", names(&dir));
    }
}

#[test]
#[ignore = "runs ffmpeg"]
fn an_existing_transcript_is_never_overwritten() {
    let models = scratch("flow_models_srt");
    let f = std::fs::File::create(models.join(ModelChoice::TinyEn.file_name())).unwrap_or_else(|e| panic!("{e}"));
    f.set_len(ModelChoice::TinyEn.bytes()).unwrap_or_else(|e| panic!("{e}"));
    let dir = scratch("flow_srt_kept");
    let src = gen(&dir, "in.mp4", Spec::new(320, 180, 25, 3));
    // the transcript of an earlier export whose video was deleted
    assert!(std::fs::write(dir.join("in_edited.srt"), b"old transcript").is_ok());
    let mut s = session_of(&src);
    s.subtitles_after_export = Some(SubtitleChoice::Sidecar);
    let snap = Snapshot::of(&s, None).unwrap_or_else(|e| panic!("{e}"));
    let r = run_export_flow(&snap, &models, &CannedTranscript(Real::software_only()), &AtomicBool::new(false), &mut |_| {}, &mut |_| {}).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(r.video, dir.join("in_edited.mp4"));
    assert_eq!(r.srt, Some(dir.join("in_edited_2.srt")), "the new transcript takes a free name");
    assert_eq!(std::fs::read(dir.join("in_edited.srt")).unwrap_or_default(), b"old transcript", "the old transcript was overwritten or deleted");
    assert!(std::fs::read_to_string(dir.join("in_edited_2.srt")).unwrap_or_default().contains("Hello there"));
}

/// Denies the current user creating files and folders in a folder; the deny is removed again when this is dropped.
struct ReadOnlyFolder(PathBuf);

#[cfg(windows)]
impl ReadOnlyFolder {
    fn new(dir: &Path) -> ReadOnlyFolder {
        let user = std::env::var("USERNAME").unwrap_or_else(|_| panic!("USERNAME is not set"));
        let o = Command::new("icacls").arg(dir).args(["/deny", &format!("{user}:(OI)(CI)(WD,AD)")]).output().unwrap_or_else(|e| panic!("icacls: {e}"));
        assert!(o.status.success(), "icacls could not make {dir:?} read-only: {}", String::from_utf8_lossy(&o.stdout));
        ReadOnlyFolder(dir.to_path_buf())
    }
}

#[cfg(windows)]
impl Drop for ReadOnlyFolder {
    fn drop(&mut self) {
        let user = std::env::var("USERNAME").unwrap_or_default();
        let _ = Command::new("icacls").arg(&self.0).args(["/remove:d", &user]).output();
    }
}

/// Unix: mode 0555 (not root: root ignores it, which the assert below would catch).
#[cfg(unix)]
impl ReadOnlyFolder {
    fn new(dir: &Path) -> ReadOnlyFolder {
        use std::os::unix::fs::PermissionsExt;
        assert!(std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o555)).is_ok(), "chmod 0555 {dir:?}");
        assert!(std::fs::File::create(dir.join(".probe")).is_err(), "{dir:?} is still writable (running as root?)");
        ReadOnlyFolder(dir.to_path_buf())
    }
}

#[cfg(unix)]
impl Drop for ReadOnlyFolder {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
    }
}

#[test]
#[ignore = "runs ffmpeg and changes the permissions of its own scratch folder"]
fn a_read_only_source_folder_exports_into_the_videos_folder() {
    let root = scratch("flow_readonly");
    let (share, videos) = (root.join("share"), root.join("Videos"));
    assert!(std::fs::create_dir_all(&share).is_ok());
    let src = gen(&share, "in.mp4", Spec::new(320, 180, 25, 3));
    let mut s = session_of(&src);
    s.adjust.contrast = 10; // a re-encode
    let snap = Snapshot::of(&s, Some(videos.clone())).unwrap_or_else(|e| panic!("{e}"));
    let guard = ReadOnlyFolder::new(&share);
    let r = run_export_flow(&snap, Path::new("none"), &Real::software_only(), &AtomicBool::new(false), &mut |_| {}, &mut |_| {});
    drop(guard);
    let r = r.unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(r.video, videos.join("in_edited.mp4"));
    assert!(r.video.exists() && probe(&r.video).is_ok());
    assert_eq!(r.notes.len(), 1);
    assert!(r.notes[0].starts_with("The folder of the original does not accept new files; saved in "), "{:?}", r.notes);
    assert_eq!(names(&share), ["in.mp4"], "nothing was created in the read-only folder");
    assert_eq!(names(&videos), ["in_edited.mp4"]);
    // without a fallback the same situation is the engine's readable refusal
    let guard = ReadOnlyFolder::new(&share);
    let snap = Snapshot::of(&s, None).unwrap_or_else(|e| panic!("{e}"));
    let e = run_export_flow(&snap, Path::new("none"), &Real::software_only(), &AtomicBool::new(false), &mut |_| {}, &mut |_| {}).err().unwrap_or_default();
    drop(guard);
    assert!(e.starts_with("cannot create ") && e.contains("in_edited.part.mp4"), "{e}");
}
