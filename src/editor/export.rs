use std::collections::VecDeque;
use crate::platform::process::SpawnTied;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::Duration;

use super::cmd::{command, export_command};
use super::project::{build_export_args, export_kind, settle_codec, total_duration_s, validate, EditProject, ExportKind};
use crate::engine::ffmpeg::assign_to_kill_on_close_job;
use crate::engine::ffmpeg_args::{encoder_name, Encoder};
use crate::settings::Codec;

const NOT_FOUND: &str = "ffmpeg not found on PATH";
const CANCEL_POLL: Duration = Duration::from_millis(100);

/// `<dir>/<stem>_edited.mp4`, then `_edited_2.mp4`, `_edited_3.mp4`... the first that does not exist.
/// Only a suggestion (nothing is reserved, another export may take the name); `export` reserves with `reserve_output`.
pub fn unique_output_path(source: &Path) -> PathBuf {
    let dir = source.parent().unwrap_or_else(|| Path::new(""));
    let stem = source.file_stem().map_or_else(|| "output".into(), |s| s.to_string_lossy());
    let first = dir.join(format!("{stem}_edited.mp4"));
    if !first.exists() {
        return first;
    }
    (2u32..)
        .map(|n| dir.join(format!("{stem}_edited_{n}.mp4")))
        .find(|p| !p.exists())
        .unwrap_or(first)
}

/// Why no name could be claimed: the folder refuses new files (read-only share, no permission), or anything else.
#[derive(Debug)]
enum ReserveError {
    Denied(String),
    Other(String),
}

impl ReserveError {
    fn text(self) -> String {
        match self {
            ReserveError::Denied(t) | ReserveError::Other(t) => t,
        }
    }
}

fn create_part(part: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new().write(true).create_new(true).open(part)
}

/// Claims the next free `<stem>_edited[_N].mp4` next to `source` and returns `(final path, part path)`.
/// The claim is the atomically created (`create_new`) empty `<name>.part.mp4`: whoever creates it owns the name, so two
/// exports can never pick, write or delete the same file. The final name is only ever created by renaming the finished
/// part file onto it, so a killed app leaves a `.part.mp4`, never a broken `_edited.mp4`.
#[cfg(test)]
fn reserve_output(source: &Path) -> Result<(PathBuf, PathBuf), String> {
    reserve_output_with(source, &mut |_| {})
}

/// `reserve_output`; `after_taken(part)` runs the moment `create_new` reports `part` already there, before anything else
/// looks at the file (a test hook that lets the previous owner rename it away at exactly that moment).
#[cfg(test)]
fn reserve_output_with(source: &Path, after_taken: &mut dyn FnMut(&Path)) -> Result<(PathBuf, PathBuf), String> {
    let dir = source.parent().unwrap_or_else(|| Path::new(""));
    reserve_in(dir, &stem_of(source), "edited", &create_part, after_taken).map_err(ReserveError::text)
}

fn stem_of(source: &Path) -> String {
    source.file_stem().map_or_else(|| "output".into(), |s| s.to_string_lossy().into_owned())
}

/// `reserve_output_or_fallback` with the name suffix `edited` (the edit export's names).
fn reserve_output_or_fallback(
    source: &Path,
    fallback: Option<&Path>,
    create: &dyn Fn(&Path) -> std::io::Result<std::fs::File>,
) -> Result<(PathBuf, PathBuf), String> {
    reserve_output_or_fallback_as(source, fallback, create, "edited")
}

/// Claims the name `<stem>_<suffix>[_N]` next to `source`; when that folder refuses new files and `fallback` (the Videos
/// folder) is another folder, claims it there instead. `create` makes the claim (tests make a folder refuse it).
fn reserve_output_or_fallback_as(
    source: &Path,
    fallback: Option<&Path>,
    create: &dyn Fn(&Path) -> std::io::Result<std::fs::File>,
    suffix: &str,
) -> Result<(PathBuf, PathBuf), String> {
    let dir = source.parent().unwrap_or_else(|| Path::new(""));
    let stem = stem_of(source);
    match reserve_in(dir, &stem, suffix, create, &mut |_| {}) {
        Ok(r) => Ok(r),
        Err(ReserveError::Denied(first)) => match fallback.filter(|f| *f != dir) {
            Some(f) => {
                std::fs::create_dir_all(f).map_err(|e| format!("{first}; cannot create {}: {e}", f.display()))?;
                reserve_in(f, &stem, suffix, create, &mut |_| {}).map_err(|e| format!("{first}; and in {}: {}", f.display(), e.text()))
            }
            None => Err(first),
        },
        Err(e) => Err(e.text()),
    }
}

fn reserve_in(
    dir: &Path,
    stem: &str,
    suffix: &str,
    create: &dyn Fn(&Path) -> std::io::Result<std::fs::File>,
    after_taken: &mut dyn FnMut(&Path),
) -> Result<(PathBuf, PathBuf), ReserveError> {
    for n in 1u32..10_000 {
        let name = if n == 1 { format!("{stem}_{suffix}") } else { format!("{stem}_{suffix}_{n}") };
        let (fin, part) = (dir.join(format!("{name}.mp4")), dir.join(format!("{name}.part.mp4")));
        if fin.exists() {
            continue;
        }
        let created = create(&part);
        if matches!(&created, Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists) {
            after_taken(&part); // before any further check, so a test can change the world right here
        }
        match created {
            Ok(_) => {
                // Another export may have finished (part renamed away) between the check above and our create.
                if fin.exists() {
                    let _ = std::fs::remove_file(&part);
                    continue;
                }
                return Ok((fin, part));
            }
            // Taken, even if its owner has already renamed it away again: the next name is free or taken, never an error.
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            // PermissionDenied: Windows reports a file that is being deleted this way.
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied && part.exists() => continue,
            Err(e) => {
                let text = format!("cannot create {}: {e}", part.display());
                return Err(if matches!(e.kind(), std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem) {
                    ReserveError::Denied(text)
                } else {
                    ReserveError::Other(text)
                });
            }
        }
    }
    Err(ReserveError::Other(format!("no free output name for {stem}_{suffix}")))
}

/// `out_time_us=1234567` gives `Some(1234567)`; `N/A`, negative values, other keys and garbage give `None`.
pub fn parse_progress_us(line: &str) -> Option<u64> {
    line.trim().strip_prefix("out_time_us=")?.parse().ok()
}

/// Runs ffmpeg with `args` (no program name; `-progress pipe:1 -nostats -loglevel error` is added after `-hide_banner`).
/// Reports `0.0..=1.0` through `on_progress` and polls `cancel` at least every 100 ms. On cancel or failure `out` is deleted.
pub fn run_export(
    args: Vec<String>,
    total_duration_s: f64,
    out: &Path,
    on_progress: &mut dyn FnMut(f64),
    cancel: &AtomicBool,
) -> Result<(), String> {
    // Failure cleanup deletes `out`, so never start on a file that is not ours.
    if out.exists() {
        return Err(format!("output file already exists: {}", out.display()));
    }
    run_export_owned("ffmpeg", args, total_duration_s, out, on_progress, cancel)
}

/// `run_export` for an `out` the caller has already claimed (the empty `.part.mp4` from `reserve_output`).
/// This function is the one place that deletes `out`, on every failure path (including ffmpeg failing to start).
fn run_export_owned(
    program: &str,
    mut args: Vec<String>,
    total_duration_s: f64,
    out: &Path,
    on_progress: &mut dyn FnMut(f64),
    cancel: &AtomicBool,
) -> Result<(), String> {
    let at = args.iter().position(|a| a == "-hide_banner").map_or(0, |i| i + 1);
    args.splice(at..at, ["-progress", "pipe:1", "-nostats", "-loglevel", "error"].map(String::from));

    // a recording may run meanwhile: the encode must not take its CPU
    let mut child = export_command(program)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn_tied()
        .map_err(|e| {
            let _ = std::fs::remove_file(out);
            if e.kind() == std::io::ErrorKind::NotFound {
                NOT_FOUND.to_string()
            } else {
                format!("failed to start ffmpeg: {e}")
            }
        })?;
    assign_to_kill_on_close_job(&child);

    let stderr_tail = Arc::new(Mutex::new(VecDeque::<String>::with_capacity(5)));
    let stderr_thread = child.stderr.take().map(|e| {
        let tail = stderr_tail.clone();
        std::thread::spawn(move || {
            let mut r = BufReader::new(e);
            let mut buf = Vec::new();
            while matches!(r.read_until(b'\n', &mut buf), Ok(n) if n > 0) {
                let line = String::from_utf8_lossy(&buf).trim_end().to_string();
                buf.clear();
                if line.is_empty() {
                    continue;
                }
                if let Ok(mut t) = tail.lock() {
                    if t.len() == 5 {
                        t.pop_front();
                    }
                    t.push_back(line);
                }
            }
        })
    });
    // Lines come over a channel so the cancel flag is still polled while ffmpeg is quiet.
    let (tx, rx) = mpsc::channel::<String>();
    let stdout_thread = child.stdout.take().map(|o| {
        std::thread::spawn(move || {
            let mut r = BufReader::new(o);
            let mut buf = Vec::new();
            while matches!(r.read_until(b'\n', &mut buf), Ok(n) if n > 0) {
                let line = String::from_utf8_lossy(&buf).trim_end().to_string();
                buf.clear();
                if tx.send(line).is_err() {
                    break;
                }
            }
        })
    });
    let join_readers = |a: Option<std::thread::JoinHandle<()>>, b: Option<std::thread::JoinHandle<()>>| {
        for t in [a, b].into_iter().flatten() {
            let _ = t.join();
        }
    };

    loop {
        if cancel.load(Ordering::SeqCst) {
            let _ = child.kill();
            let _ = child.wait();
            // Readers are not joined: the child is dead so they end on their own, and on Windows a pipe handle
            // inherited by a grandchild can delay EOF.
            drop(rx);
            let _ = std::fs::remove_file(out);
            return Err("export cancelled".into());
        }
        match rx.recv_timeout(CANCEL_POLL) {
            Ok(line) => {
                if let (Some(us), true) = (parse_progress_us(&line), total_duration_s > 0.0) {
                    // 1.0 is reserved for the single success call below.
                    on_progress((us as f64 / 1_000_000.0 / total_duration_s).clamp(0.0, 0.999));
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    let status = child.wait().map_err(|e| format!("waiting for ffmpeg: {e}"));
    join_readers(stdout_thread, stderr_thread);
    let status = match status {
        Ok(st) => st,
        Err(e) => {
            let _ = std::fs::remove_file(out);
            return Err(e);
        }
    };
    if !status.success() {
        let _ = std::fs::remove_file(out);
        let tail = stderr_tail.lock().map(|t| t.iter().cloned().collect::<Vec<_>>().join(" | ")).unwrap_or_default();
        return Err(format!("ffmpeg exited with {status}: {tail}"));
    }
    if !std::fs::metadata(out).is_ok_and(|m| m.len() > 0) {
        let _ = std::fs::remove_file(out);
        return Err("ffmpeg finished but produced no output".into());
    }
    on_progress(1.0);
    Ok(())
}

/// True when `enc` encodes one synthetic frame within 20 s. Unlike the recorder's probe this needs no desktop:
/// `ddagrab` blocks forever in a session without a display, which would hang every export.
fn encoder_works(codec: Codec, enc: Encoder) -> bool {
    encoder_works_with("ffmpeg", codec, enc)
}

fn encoder_works_with(program: &str, codec: Codec, enc: Encoder) -> bool {
    // the export graph has no `hwupload` tail: a forced VA-API export falls back with the usual notice
    if enc == Encoder::Vaapi {
        return false;
    }
    let Ok(mut child) = command(program)
        .args(["-hide_banner", "-f", "lavfi", "-i", "testsrc2=s=640x360:r=1:d=1", "-frames:v", "1", "-c:v", encoder_name(codec, enc), "-f", "null", "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn_tied()
    else {
        return false;
    };
    assign_to_kill_on_close_job(&child);
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        match child.try_wait() {
            Ok(Some(st)) => return st.success(),
            Ok(None) if std::time::Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

/// The hardware encoders Automatic tries, in order.
fn hw_candidates(macos: bool) -> &'static [Encoder] {
    if macos { &[Encoder::Videotoolbox] } else { &[Encoder::Nvenc, Encoder::Amf, Encoder::Qsv] }
}

/// ffmpeg's words for an encoder that never started (no driver, session limit), as opposed to a failure of the run.
fn encoder_failed(err: &str) -> bool {
    err.contains("Error while opening encoder") || err.contains("Could not open encoder")
}

/// First working of `hw_candidates`, then software. A hardware hit is cached per codec for the process.
fn pick_encoder(codec: Codec) -> Encoder {
    static HEVC: OnceLock<Encoder> = OnceLock::new();
    static H264: OnceLock<Encoder> = OnceLock::new();
    let cell = match codec {
        Codec::Hevc => &HEVC,
        Codec::H264 => &H264,
        // editor AV1 is libsvtav1, with its own quality table
        Codec::Av1 => return Encoder::Software,
    };
    pick_encoder_with(cell, |enc| encoder_works(codec, enc))
}

/// The software choice is a probe result too (libx264 or libopenh264): resolved before the argv names the encoder, for
/// every chooser (the real probe, a forced pick, the tests' fixed `software_only`). A failure is left to ffmpeg to report.
fn resolve_software(codec: Codec, enc: Encoder) {
    if enc == Encoder::Software {
        let _ = crate::engine::ffmpeg::software_encoder(codec);
    }
}

/// `pick_encoder` with the "does this encoder work" step injected. Software is not cached: when both hardware
/// probes fail the cause may be transient (driver busy, GPU resetting), so the next export probes again.
fn pick_encoder_with(cell: &OnceLock<Encoder>, works: impl Fn(Encoder) -> bool) -> Encoder {
    if let Some(e) = cell.get() {
        return *e;
    }
    for &enc in hw_candidates(cfg!(target_os = "macos")) {
        if works(enc) {
            let _ = cell.set(enc);
            return enc;
        }
    }
    Encoder::Software
}

/// `pick_encoder` honouring the user's choice, plus the fallback notice; Auto is the shared cached probe, a forced
/// choice is probed fresh (an export is rare and the probe has a deadline).
pub fn pick_encoder_pref(codec: Codec, pref: crate::settings::EncoderPref) -> (Encoder, Option<&'static str>) {
    if codec == Codec::Av1 {
        return (Encoder::Software, None);
    }
    pick_encoder_pref_with(pref, || pick_encoder(codec), |enc| encoder_works(codec, enc))
}

fn pick_encoder_pref_with(
    pref: crate::settings::EncoderPref,
    auto: impl Fn() -> Encoder,
    works: impl Fn(Encoder) -> bool,
) -> (Encoder, Option<&'static str>) {
    if pref == crate::settings::EncoderPref::Auto {
        return (auto(), None);
    }
    crate::engine::choose(pref, &works)
}

/// A finished export. `leftover_part` is set when the file was published but its `.part.mp4` could not be deleted
/// (something holds it open); the caller may tell the user or retry the delete later.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Exported {
    pub path: PathBuf,
    pub leftover_part: Option<PathBuf>,
    /// Set when the chosen encoder was unavailable and the automatic one ran (`ENCODER_FALLBACK`).
    pub note: Option<&'static str>,
}

/// `export_report` for callers that only need the output path.
pub fn export(p: &EditProject, on_progress: &mut dyn FnMut(f64), cancel: &AtomicBool) -> Result<PathBuf, String> {
    export_report(p, on_progress, cancel).map(|e| e.path)
}

/// Validates, picks the encoder (re-encode only), reserves the output name next to the first clip, runs ffmpeg into
/// `<name>.part.mp4` and publishes it as `<name>.mp4` when it succeeded. Failure and cancel delete only the part file.
pub fn export_report(p: &EditProject, on_progress: &mut dyn FnMut(f64), cancel: &AtomicBool) -> Result<Exported, String> {
    export_report_with(p, &pick_encoder, on_progress, cancel)
}

/// The encoder the engine picks for `codec` (NVENC, AMF, software), for callers that pass a chooser to `export_report_in`.
pub fn auto_encoder(codec: Codec) -> Encoder {
    pick_encoder(codec)
}

/// A source file that is not there any more (moved or deleted since it was opened) is named instead of left to ffmpeg's
/// error, and before anything is created next to it.
fn check_sources(p: &EditProject) -> Result<(), String> {
    match p.clips.iter().find(|c| !c.path.is_file()) {
        Some(c) => Err(format!("The source video is missing: {} (was it moved or deleted?)", c.path.display())),
        None => Ok(()),
    }
}

/// `export_report` with the encoder choice injected (`choose` is asked only for a re-encode): tests pass software, so no
/// GPU probe runs.
pub fn export_report_with(
    p: &EditProject,
    choose: &dyn Fn(Codec) -> Encoder,
    on_progress: &mut dyn FnMut(f64),
    cancel: &AtomicBool,
) -> Result<Exported, String> {
    export_report_in(p, choose, None, &create_part, on_progress, cancel)
}

/// `export_report_with` that falls back to the Videos folder, for the app (see `export_report_in`).
pub fn export_report_fallback(
    p: &EditProject,
    choose: &dyn Fn(Codec) -> (Encoder, Option<&'static str>),
    fallback: Option<&Path>,
    on_progress: &mut dyn FnMut(f64),
    cancel: &AtomicBool,
) -> Result<Exported, String> {
    let note = std::cell::Cell::new(None);
    let used = std::cell::Cell::new(Encoder::Software);
    let pick = |c| {
        let (e, n) = choose(c);
        note.set(n);
        used.set(e);
        e
    };
    let mut done = match export_report_in(p, &pick, fallback, &create_part, on_progress, cancel) {
        // a hardware encoder that passed its probe can still refuse the real job
        Err(e) if used.get() != Encoder::Software && !cancel.load(Ordering::Relaxed) && encoder_failed(&e) => {
            note.set(Some(crate::engine::ENCODER_FALLBACK));
            export_report_in(p, &|_| Encoder::Software, fallback, &create_part, on_progress, cancel)?
        }
        done => done?,
    };
    done.note = note.get();
    Ok(done)
}

/// `export_report_with` that falls back to the folder `fallback` (the Videos folder) when the folder of the first clip
/// refuses new files (a read-only share, no permission); the finished file then lies in `fallback`. `create` makes the
/// claim on a name (`create_part` in the app).
pub fn export_report_in(
    p: &EditProject,
    choose: &dyn Fn(Codec) -> Encoder,
    fallback: Option<&Path>,
    create: &dyn Fn(&Path) -> std::io::Result<std::fs::File>,
    on_progress: &mut dyn FnMut(f64),
    cancel: &AtomicBool,
) -> Result<Exported, String> {
    validate(p)?;
    check_sources(p)?;
    let mut p = p.clone();
    let enc = match export_kind(&p) {
        ExportKind::Reencode => {
            let enc = settle_codec(&mut p, choose);
            resolve_software(p.output.codec, enc);
            enc
        }
        ExportKind::Copy => Encoder::Software, // ignored by the stream-copy args
    };
    let (out, part) = reserve_output_or_fallback(&p.clips[0].path, fallback, create)?;
    let mut args = build_export_args(&p, enc, &part);
    // The part file exists (our reservation) and is ours, so ffmpeg may write into it.
    if let Some(a) = args.first_mut().filter(|a| *a == "-n") {
        *a = "-y".into();
    }
    let leftover_part =
        run_and_publish(&out, &part, || run_export_owned("ffmpeg", args, total_duration_s(&p), &part, on_progress, cancel))?;
    Ok(Exported { path: out, leftover_part, note: None })
}

/// Runs ffmpeg into a new `<stem>_<suffix>[_N].mp4` next to `source` (the Videos folder when that folder refuses new
/// files) and returns its path. `args` gets the claimed `.part.mp4` path and returns the full ffmpeg arguments. `source`
/// is only read. Failure and cancel delete the part file; a part that cannot be deleted after publish is not reported.
pub fn export_new(
    source: &Path,
    suffix: &str,
    fallback: Option<&Path>,
    total_s: f64,
    args: &dyn Fn(&Path) -> Vec<String>,
    on_progress: &mut dyn FnMut(f64),
    cancel: &AtomicBool,
) -> Result<PathBuf, String> {
    let (out, part) = reserve_output_or_fallback_as(source, fallback, &create_part, suffix)?;
    let mut args = args(&part);
    // The part file exists (our reservation) and is ours, so ffmpeg may write into it.
    if let Some(a) = args.first_mut().filter(|a| *a == "-n") {
        *a = "-y".into();
    }
    run_and_publish(&out, &part, || run_export_owned("ffmpeg", args, total_s, &part, on_progress, cancel))?;
    Ok(out)
}

/// Runs the export into `part`, then publishes it as `out`; returns the part file if it could not be deleted afterwards.
/// `run` owns the deletion of `part` on failure; doing it again here could delete another export's reservation that took
/// the same name in between.
fn run_and_publish(out: &Path, part: &Path, run: impl FnOnce() -> Result<(), String>) -> Result<Option<PathBuf>, String> {
    run()?;
    publish(part, out)
}

/// Gives the finished `part` its final name without ever replacing an existing file (`fs::rename` silently does on
/// Windows). A hard link fails with `AlreadyExists` atomically; on file systems without hard links (FAT/exFAT, some
/// shares) it falls back to an existence check and `rename`, which leaves a window of two syscalls in which a file created
/// under `out` would be replaced. Only the export that holds `part` ever creates `out`, so that needs a foreign process.
/// On any failure the finished export stays as `part` and the error says so. After a hard link the part file is deleted,
/// retried 5 times 100 ms apart (an indexer or virus scanner may hold it for a moment); if that still fails the export is
/// published all the same and the part file is returned as the leftover.
fn publish(part: &Path, out: &Path) -> Result<Option<PathBuf>, String> {
    publish_with(part, out, &|p| std::fs::remove_file(p), Duration::from_millis(100))
}

fn publish_with(
    part: &Path,
    out: &Path,
    remove: &dyn Fn(&Path) -> std::io::Result<()>,
    retry_delay: Duration,
) -> Result<Option<PathBuf>, String> {
    let kept = |why: String| format!("cannot publish {}: {why}; the finished export was kept as {}", out.display(), part.display());
    match std::fs::hard_link(part, out) {
        Ok(()) => {
            for attempt in 0..=5 {
                if attempt > 0 {
                    std::thread::sleep(retry_delay);
                }
                if remove(part).is_ok() || !part.exists() {
                    return Ok(None);
                }
            }
            Ok(Some(part.to_path_buf()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(kept("a file with that name appeared meanwhile".into())),
        Err(_) if out.exists() => Err(kept("a file with that name appeared meanwhile".into())),
        Err(_) => std::fs::rename(part, out).map(|()| None).map_err(|e| kept(e.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("editor_export_unit_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        assert!(std::fs::create_dir_all(&d).is_ok());
        d
    }

    #[test]
    fn unique_name_plain_when_free() {
        let d = temp_dir("free");
        assert_eq!(unique_output_path(&d.join("a.mkv")), d.join("a_edited.mp4"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn unique_name_skips_existing() {
        let d = temp_dir("taken");
        for n in ["a_edited.mp4", "a_edited_2.mp4"] {
            assert!(std::fs::write(d.join(n), b"x").is_ok());
        }
        assert_eq!(unique_output_path(&d.join("a.mp4")), d.join("a_edited_3.mp4"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn reserve_output_hands_out_distinct_names_and_creates_only_part_files() {
        let d = temp_dir("reserve");
        let src = d.join("a.mkv");
        let (f1, p1) = reserve_output(&src).unwrap_or_default();
        let (f2, p2) = reserve_output(&src).unwrap_or_default();
        assert_eq!((f1.clone(), p1.clone()), (d.join("a_edited.mp4"), d.join("a_edited.part.mp4")));
        assert_eq!((f2.clone(), p2.clone()), (d.join("a_edited_2.mp4"), d.join("a_edited_2.part.mp4")));
        assert!(p1.exists() && p2.exists() && !f1.exists() && !f2.exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn reserve_output_skips_finished_outputs_and_stale_parts() {
        let d = temp_dir("reserve_skip");
        for n in ["a_edited.mp4", "a_edited_2.part.mp4"] {
            assert!(std::fs::write(d.join(n), b"x").is_ok());
        }
        let got = reserve_output(&d.join("a.mp4")).map(|r| r.0);
        assert_eq!(got, Ok(d.join("a_edited_3.mp4")));
        // Nothing it skipped was touched.
        assert_eq!(std::fs::read(d.join("a_edited_2.part.mp4")).unwrap_or_default(), b"x");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn concurrent_reservations_never_share_a_name() {
        let d = temp_dir("reserve_race");
        let src = d.join("a.mp4");
        let names: Vec<PathBuf> = std::thread::scope(|s| {
            let hs: Vec<_> = (0..16).map(|_| s.spawn(|| reserve_output(&src).map(|r| r.1).unwrap_or_default())).collect();
            hs.into_iter().map(|h| h.join().unwrap_or_default()).collect()
        });
        let mut uniq = names.clone();
        uniq.sort();
        uniq.dedup();
        assert_eq!(uniq.len(), 16, "{names:?}");
        assert!(names.iter().all(|n| n.exists()));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Several threads reserve, publish and delete under one source name, so `create_new` keeps losing to a name whose
    /// owner renames the part file away a moment later. That must mean "try the next name", never an error, and a name
    /// must never be handed to two threads at once.
    #[test]
    fn reservation_stress_never_errors_and_never_shares_a_name() {
        use std::collections::HashSet;
        use std::sync::Mutex;
        let d = temp_dir("reserve_stress");
        let src = d.join("a.mp4");
        let held = Mutex::new(HashSet::new());
        std::thread::scope(|s| {
            for _ in 0..16 {
                s.spawn(|| {
                    for _ in 0..50 {
                        let (fin, part) = reserve_output(&src).unwrap_or_else(|e| panic!("reservation failed: {e}"));
                        // Uniqueness is checked where the name is handed out and held until the export is published.
                        let fresh = held.lock().map(|mut h| h.insert(fin.clone())).unwrap_or(false);
                        assert!(fresh, "{fin:?} handed out while another thread still held it");
                        assert!(publish(&part, &fin).is_ok());
                        // From here on the published file itself blocks the name, so release it in the set first: it cannot
                        // be released after the delete below, because another thread may reserve the name the moment the
                        // file is gone.
                        if let Ok(mut h) = held.lock() {
                            h.remove(&fin);
                        }
                        let _ = std::fs::remove_file(&fin);
                    }
                });
            }
        });
        assert!(held.lock().map(|h| h.is_empty()).unwrap_or(false));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_name_whose_owner_renames_it_away_mid_check_is_skipped_not_an_error() {
        let d = temp_dir("reserve_vanish");
        let first = d.join("a_edited.part.mp4");
        assert!(std::fs::write(&first, b"x").is_ok());
        // The owner publishes (part renamed away) right after our create_new saw it.
        let got = reserve_output_with(&d.join("a.mp4"), &mut |part| {
            let _ = std::fs::remove_file(part);
        });
        assert_eq!(got.map(|r| r.0), Ok(d.join("a_edited_2.mp4")));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_failed_run_does_not_delete_a_reservation_that_took_its_name() {
        let d = temp_dir("single_owner");
        let src = d.join("a.mp4");
        let (out, part) = reserve_output(&src).unwrap_or_default();
        let mut second = PathBuf::new();
        let r = run_and_publish(&out, &part, || {
            // What `run_export_owned` does on failure, then another export takes the freed name right away.
            let _ = std::fs::remove_file(&part);
            second = reserve_output(&src).map(|r| r.1).unwrap_or_default();
            Err("ffmpeg exited with 1".to_string())
        });
        assert_eq!(r, Err("ffmpeg exited with 1".to_string()));
        assert_eq!(second, part, "the freed name is handed out again");
        assert!(second.exists(), "the failed export deleted the other export's reservation");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn publish_never_replaces_a_file_that_appeared_under_the_final_name() {
        let d = temp_dir("publish");
        let (out, part) = reserve_output(&d.join("a.mp4")).unwrap_or_default();
        assert!(std::fs::write(&part, b"export").is_ok());
        assert!(std::fs::write(&out, b"someone else").is_ok()); // created after the reservation, before the publish
        let e = publish(&part, &out).err().unwrap_or_default();
        assert!(e.contains("appeared meanwhile") && e.contains("kept as"), "{e}");
        assert_eq!(std::fs::read(&out).unwrap_or_default(), b"someone else");
        assert_eq!(std::fs::read(&part).unwrap_or_default(), b"export", "the finished export must survive");
        // Without a clash it publishes and leaves no part file.
        let _ = std::fs::remove_file(&out);
        assert_eq!(publish(&part, &out), Ok(None));
        assert_eq!(std::fs::read(&out).unwrap_or_default(), b"export");
        assert!(!part.exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn publish_retries_the_part_delete_and_reports_a_leftover() {
        use std::cell::Cell;
        let d = temp_dir("publish_retry");
        let (out, part) = reserve_output(&d.join("a.mp4")).unwrap_or_default();
        let tries = Cell::new(0);
        // The part file stays locked for the first two attempts, then the delete works.
        let flaky = |p: &Path| {
            tries.set(tries.get() + 1);
            if tries.get() < 3 { Err(std::io::Error::other("busy")) } else { std::fs::remove_file(p) }
        };
        assert_eq!(publish_with(&part, &out, &flaky, Duration::from_millis(1)), Ok(None));
        assert_eq!(tries.get(), 3);
        assert!(out.exists() && !part.exists());

        // Locked for good: 1 try + 5 retries, then published anyway with the leftover reported.
        let (out2, part2) = reserve_output(&d.join("a.mp4")).unwrap_or_default();
        tries.set(0);
        let stuck = |_: &Path| {
            tries.set(tries.get() + 1);
            Err(std::io::Error::other("busy"))
        };
        assert_eq!(publish_with(&part2, &out2, &stuck, Duration::from_millis(1)), Ok(Some(part2.clone())));
        assert_eq!(tries.get(), 6);
        assert!(out2.exists() && part2.exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A part file held open without FILE_SHARE_DELETE (antivirus, indexer) cannot be deleted on Windows.
    #[cfg(windows)]
    #[test]
    fn publish_reports_a_part_file_that_stays_locked() {
        use std::os::windows::fs::OpenOptionsExt;
        let d = temp_dir("publish_locked");
        let (out, part) = reserve_output(&d.join("a.mp4")).unwrap_or_default();
        assert!(std::fs::write(&part, b"export").is_ok());
        let share_read_write = 3; // FILE_SHARE_READ | FILE_SHARE_WRITE, no FILE_SHARE_DELETE
        let held = std::fs::OpenOptions::new().read(true).share_mode(share_read_write).open(&part);
        assert!(held.is_ok(), "cannot hold the part file open");
        let r = publish(&part, &out);
        assert_eq!(r, Ok(Some(part.clone())), "published, with the leftover reported");
        assert_eq!(std::fs::read(&out).unwrap_or_default(), b"export");
        drop(held);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn ffmpeg_missing_is_reported_and_the_part_file_is_deleted() {
        let d = temp_dir("spawn_missing");
        let (_, part) = reserve_output(&d.join("a.mp4")).unwrap_or_default();
        assert!(part.exists());
        let r = run_export_owned("ffmpeg-does-not-exist-xyz", vec!["-i".into(), "x".into()], 1.0, &part, &mut |_| {}, &AtomicBool::new(false));
        assert!(r.as_ref().err().is_some_and(|e| e.contains("ffmpeg not found on PATH")), "{r:?}");
        assert!(!part.exists(), "part file left behind");
        assert_eq!(std::fs::read_dir(&d).map(|rd| rd.count()).unwrap_or(99), 0);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The export child really runs below normal priority: a batch file stands in for ffmpeg and writes the priority
    /// class it was started with (a child of a below-normal process inherits it) into the output file.
    #[cfg(windows)]
    #[test]
    fn the_export_child_runs_at_below_normal_priority() {
        let d = temp_dir("priority");
        let (_, part) = reserve_output(&d.join("a.mp4")).unwrap_or_default();
        let bat = d.join("fake-ffmpeg.bat");
        // arguments: -hide_banner, then the five that run_export_owned adds, then the output path (%7)
        let script = "@echo off\r\n\"%SystemRoot%\\System32\\WindowsPowerShell\\v1.0\\powershell.exe\" -NoProfile -Command \"(Get-Process -Id $PID).PriorityClass\" > \"%~7\"\r\n";
        assert!(std::fs::write(&bat, script).is_ok());
        let args = vec!["-hide_banner".to_string(), part.to_string_lossy().into_owned()];
        let r = run_export_owned(&bat.to_string_lossy(), args, 1.0, &part, &mut |_| {}, &AtomicBool::new(false));
        assert_eq!(r, Ok(()));
        assert_eq!(std::fs::read_to_string(&part).unwrap_or_default().trim(), "BelowNormal");
        let _ = std::fs::remove_dir_all(&d);
    }

    fn project_of(path: &Path, adjust_brightness: i32) -> EditProject {
        use crate::editor::adjust::Adjustments;
        use crate::editor::probe::MediaInfo;
        use crate::editor::project::{Clip, Output, SubtitleMode};
        use crate::settings::Quality;
        let info = MediaInfo {
            duration_s: 3.0,
            width: 320,
            height: 180,
            fps: 25.0,
            fps_num: 25,
            fps_den: 1,
            pix_fmt: "yuv420p".into(),
            vcodec: "h264".into(),
            acodec: None,
            bit_rate: None,
            size_bytes: 0,
        };
        EditProject {
            clips: vec![Clip { path: path.to_path_buf(), info, segments: Vec::new() }],
            adjust: Adjustments { brightness: adjust_brightness, ..Adjustments::default() },
            output: Output { fps: None, smooth_fps: false, scale: None, codec: Codec::H264, codec_auto: false, opus: false, quality: Quality::Balanced, subtitles: SubtitleMode::None },
        }
    }

    #[test]
    fn a_missing_source_is_a_readable_error_and_nothing_is_created() {
        let d = temp_dir("missing_source");
        let gone = d.join("deleted.mp4");
        let r = export_report_with(&project_of(&gone, 0), &|_| panic!("no encoder is asked for"), &mut |_| {}, &AtomicBool::new(false));
        let e = r.err().unwrap_or_default();
        assert!(e.starts_with("The source video is missing: ") && e.contains("deleted.mp4") && e.contains("moved or deleted"), "{e}");
        assert_eq!(std::fs::read_dir(&d).map(|rd| rd.count()).unwrap_or(99), 0, "a part file was created for a source that is not there");
        // a directory is not a video either
        let e = export_report_with(&project_of(&d, 0), &|_| Encoder::Software, &mut |_| {}, &AtomicBool::new(false)).err().unwrap_or_default();
        assert!(e.starts_with("The source video is missing: "), "{e}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_encoder_is_chosen_by_the_caller_and_only_for_a_re_encode() {
        use std::cell::Cell;
        let d = temp_dir("choose");
        let src = d.join("garbage.mp4"); // ffmpeg rejects it: only the choice and the clean-up are looked at
        assert!(std::fs::write(&src, b"not a video").is_ok());
        let asked = Cell::new(0);
        let choose = |c: Codec| {
            assert_eq!(c, Codec::H264);
            asked.set(asked.get() + 1);
            Encoder::Software
        };
        let _ = export_report_with(&project_of(&src, 20), &choose, &mut |_| {}, &AtomicBool::new(false));
        assert_eq!(asked.get(), 1, "a re-encode asks for an encoder");
        let _ = export_report_with(&project_of(&src, 0), &choose, &mut |_| {}, &AtomicBool::new(false));
        assert_eq!(asked.get(), 1, "a stream copy needs none");
        assert_eq!(std::fs::read_dir(&d).map(|rd| rd.count()).unwrap_or(99), 1, "only the source is left");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A creator that refuses every claim inside `refused` the way a read-only share does.
    fn refusing(refused: PathBuf, kind: std::io::ErrorKind) -> impl Fn(&Path) -> std::io::Result<std::fs::File> {
        move |part: &Path| {
            if part.starts_with(&refused) {
                Err(std::io::Error::new(kind, "refused for the test"))
            } else {
                create_part(part)
            }
        }
    }

    #[test]
    fn a_folder_that_refuses_new_files_exports_into_the_fallback_folder() {
        let d = temp_dir("fallback");
        let (ro, videos) = (d.join("readonly_share"), d.join("Videos")); // Videos does not exist yet
        assert!(std::fs::create_dir_all(&ro).is_ok());
        let src = ro.join("a.mp4");
        let deny = refusing(ro.clone(), std::io::ErrorKind::PermissionDenied);
        let (out, part) = reserve_output_or_fallback(&src, Some(&videos), &deny).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!((out, part.clone()), (videos.join("a_edited.mp4"), videos.join("a_edited.part.mp4")));
        assert!(part.exists(), "the claim is made in the fallback folder");
        assert_eq!(std::fs::read_dir(&ro).map(|rd| rd.count()).unwrap_or(99), 0, "nothing was created in the folder that refused");
        // the read-only-file-system kind counts as refused too
        let (out, _) = reserve_output_or_fallback(&src, Some(&videos), &refusing(ro.clone(), std::io::ErrorKind::ReadOnlyFilesystem)).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(out, videos.join("a_edited_2.mp4"), "the first name there is taken, the next one is claimed");
        // a folder that accepts files is used as before, the fallback is not touched
        let ok_src = d.join("b.mp4");
        let (out, _) = reserve_output_or_fallback(&ok_src, Some(&videos), &deny).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(out, d.join("b_edited.mp4"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn without_a_usable_fallback_the_refusal_is_the_error() {
        let d = temp_dir("no_fallback");
        let (ro, videos) = (d.join("ro"), d.join("Videos"));
        assert!(std::fs::create_dir_all(&ro).is_ok());
        let src = ro.join("a.mp4");
        let deny = refusing(ro.clone(), std::io::ErrorKind::PermissionDenied);
        // no fallback, or the fallback is the same folder
        for fallback in [None, Some(ro.as_path())] {
            let e = reserve_output_or_fallback(&src, fallback, &deny).err().unwrap_or_default();
            assert!(e.starts_with("cannot create ") && e.contains("a_edited.part.mp4") && !e.contains("; and in "), "{e}");
        }
        // an error that is not a refusal (the folder is gone) does not fall back
        let gone = refusing(ro.clone(), std::io::ErrorKind::NotFound);
        let e = reserve_output_or_fallback(&src, Some(&videos), &gone).err().unwrap_or_default();
        assert!(e.starts_with("cannot create "), "{e}");
        assert!(!videos.exists(), "the fallback folder was made for an error that is not a refusal");
        // the fallback refuses too: both are named
        let both = refusing(d.clone(), std::io::ErrorKind::PermissionDenied);
        let e = reserve_output_or_fallback(&src, Some(&videos), &both).err().unwrap_or_default();
        assert!(e.contains("cannot create") && e.contains("; and in ") && e.contains("Videos"), "{e}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_engine_claims_in_the_fallback_when_the_source_folder_refuses() {
        use std::cell::RefCell;
        let d = temp_dir("engine_fallback");
        let (ro, videos) = (d.join("ro"), d.join("Videos"));
        assert!(std::fs::create_dir_all(&ro).is_ok());
        let src = ro.join("garbage.mp4"); // ffmpeg rejects it; only where the claim was made is looked at
        assert!(std::fs::write(&src, b"not a video").is_ok());
        let claims = RefCell::new(Vec::new());
        let deny = refusing(ro.clone(), std::io::ErrorKind::PermissionDenied);
        let create = |part: &Path| {
            claims.borrow_mut().push(part.to_path_buf());
            deny(part)
        };
        let _ = export_report_in(&project_of(&src, 20), &|_| Encoder::Software, Some(&videos), &create, &mut |_| {}, &AtomicBool::new(false));
        let claims = claims.into_inner();
        assert_eq!(claims.first().map(|p| p.starts_with(&ro)), Some(true), "the source folder is tried first: {claims:?}");
        assert!(claims.last().is_some_and(|p| p.starts_with(&videos)), "then the fallback: {claims:?}");
        assert_eq!(std::fs::read_dir(&videos).map(|rd| rd.count()).unwrap_or(99), 0, "the failed export left nothing in the fallback");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn reserve_output_in_a_missing_directory_is_an_error() {
        let d = temp_dir("reserve_missing");
        let e = reserve_output(&d.join("no_such_dir").join("a.mp4")).err().unwrap_or_default();
        assert!(e.contains("cannot create"), "{e}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn export_new_never_takes_an_existing_name() {
        let d = temp_dir("export_new_taken");
        let src = d.join("a.mp4");
        assert!(std::fs::write(d.join("a_small.mp4"), b"x").is_ok());
        let seen = std::cell::RefCell::new(None);
        let args = |part: &Path| {
            *seen.borrow_mut() = Some(part.to_path_buf());
            vec!["-i".to_string(), d.join("no_such_input.mp4").display().to_string(), part.display().to_string()]
        };
        let r = export_new(&src, "small", None, 1.0, &args, &mut |_| {}, &AtomicBool::new(false));
        assert!(r.is_err(), "a missing input must fail: {r:?}");
        assert_eq!(seen.into_inner(), Some(d.join("a_small_2.part.mp4")), "the claim must skip the taken a_small.mp4");
        assert_eq!(std::fs::read(d.join("a_small.mp4")).unwrap_or_default(), b"x", "the finished file was touched");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn export_new_failure_leaves_no_part() {
        let d = temp_dir("export_new_fail");
        let src = d.join("a.mp4");
        assert!(std::fs::write(&src, b"source bytes").is_ok());
        let args = |part: &Path| vec!["-i".to_string(), d.join("no_such_input.mp4").display().to_string(), part.display().to_string()];
        let r = export_new(&src, "trim", None, 1.0, &args, &mut |_| {}, &AtomicBool::new(false));
        assert!(r.is_err(), "{r:?}");
        let mut names: Vec<String> = std::fs::read_dir(&d).map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default();
        names.sort();
        assert_eq!(names, ["a.mp4"], "a failed run must leave no part or final file");
        assert_eq!(std::fs::read(&src).unwrap_or_default(), b"source bytes", "the original was changed");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn automatic_export_tries_videotoolbox_on_macos_only() {
        assert_eq!(hw_candidates(true), [Encoder::Videotoolbox]);
        assert_eq!(hw_candidates(false), [Encoder::Nvenc, Encoder::Amf, Encoder::Qsv]);
    }

    #[test]
    fn only_an_encoder_that_did_not_open_is_retried_in_software() {
        assert!(encoder_failed("ffmpeg exited with 1: Error while opening encoder - maybe incorrect parameters"));
        assert!(encoder_failed("[h264_nvenc] Could not open encoder before EOF"));
        assert!(!encoder_failed("No space left on device"));
    }

    /// AMF does not exist on this machine, so the chosen encoder fails when ffmpeg opens it.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_hardware_encoder_that_fails_to_open_is_replaced_by_software() {
        let d = temp_dir("hw_retry");
        let src = d.join("a.mp4");
        let made = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-f", "lavfi", "-i", "testsrc2=s=320x180:r=25:d=3", "-c:v", "libx264", "-pix_fmt", "yuv420p"])
            .arg(&src)
            .status();
        assert!(made.is_ok_and(|s| s.success()));
        // an encoder ffmpeg has but this machine cannot open: AMF where it is built in (no AMD runtime), else NVENC
        // (Ubuntu's ffmpeg has no AMF, and CI runners have no NVIDIA card)
        let help = std::process::Command::new("ffmpeg").args(["-hide_banner", "-h", "encoder=hevc_amf"]).output().unwrap();
        let hw = if String::from_utf8_lossy(&help.stdout).starts_with("Encoder hevc_amf") { Encoder::Amf } else { Encoder::Nvenc };
        let done = export_report_fallback(&project_of(&src, 20), &|_| (hw, None), None, &mut |_| {}, &AtomicBool::new(false))
            .expect("software takes over");
        assert!(done.path.is_file());
        assert_eq!(done.note, Some(crate::engine::ENCODER_FALLBACK));
    }

    #[test]
    fn nvenc_that_works_is_picked_and_cached() {
        let cell = OnceLock::new();
        assert_eq!(pick_encoder_with(&cell, |_| true), Encoder::Nvenc);
        assert_eq!(cell.get(), Some(&Encoder::Nvenc));
        assert_eq!(pick_encoder_with(&cell, |_| panic!("must use cache")), Encoder::Nvenc);
    }

    #[test]
    fn amf_is_next_when_nvenc_fails() {
        let cell = OnceLock::new();
        assert_eq!(pick_encoder_with(&cell, |e| e == Encoder::Amf), Encoder::Amf);
        assert_eq!(cell.get(), Some(&Encoder::Amf));
    }

    #[test]
    fn software_fallback_is_not_cached() {
        use std::cell::Cell;
        let cell = OnceLock::new();
        let probes = Cell::new(0);
        let none_work = |_| {
            probes.set(probes.get() + 1);
            false
        };
        assert_eq!(pick_encoder_with(&cell, none_work), Encoder::Software);
        assert!(cell.get().is_none());
        assert_eq!(pick_encoder_with(&cell, none_work), Encoder::Software);
        assert_eq!(probes.get(), 6, "second call must probe NVENC, AMF and QSV again");
        // The hardware came back: it is picked and cached.
        assert_eq!(pick_encoder_with(&cell, |e| e == Encoder::Nvenc), Encoder::Nvenc);
    }

    #[test]
    fn export_honours_setting() {
        use crate::settings::EncoderPref;
        let auto = || -> Encoder { panic!("a forced choice never asks the automatic probe") };
        let no_gpu = |e| {
            assert_eq!(e, Encoder::Software, "no GPU probe for a forced software export");
            true
        };
        assert_eq!(pick_encoder_pref_with(EncoderPref::Software, auto, no_gpu), (Encoder::Software, None));
        assert_eq!(pick_encoder_pref_with(EncoderPref::Amf, auto, |e| e == Encoder::Amf), (Encoder::Amf, None));
    }

    #[test]
    fn a_forced_encoder_that_fails_the_probe_returns_the_fallback_note_and_auto_none() {
        use crate::settings::EncoderPref;
        let auto = || Encoder::Software;
        assert_eq!(pick_encoder_pref_with(EncoderPref::Amf, auto, |_| false), (Encoder::Software, Some(crate::engine::ENCODER_FALLBACK)));
        assert_eq!(pick_encoder_pref_with(EncoderPref::Auto, auto, |_| panic!("auto uses the shared probe")), (Encoder::Software, None));
    }

    #[test]
    fn auto_goes_through_the_shared_cached_probe() {
        use crate::settings::EncoderPref;
        let cell = OnceLock::new();
        let probes = std::cell::Cell::new(0);
        let works = |_| {
            probes.set(probes.get() + 1);
            true
        };
        for _ in 0..2 {
            let auto = || pick_encoder_with(&cell, works);
            assert_eq!(pick_encoder_pref_with(EncoderPref::Auto, auto, |_| panic!("no private probe")), (Encoder::Nvenc, None));
        }
        assert_eq!(probes.get(), 1, "second Auto export must hit the cache");
    }

    #[test]
    fn missing_ffmpeg_means_software() {
        for enc in [Encoder::Nvenc, Encoder::Amf] {
            assert!(!encoder_works_with("ffmpeg-does-not-exist-xyz", Codec::Hevc, enc));
        }
        let cell = OnceLock::new();
        let r = pick_encoder_with(&cell, |enc| encoder_works_with("ffmpeg-does-not-exist-xyz", Codec::H264, enc));
        assert_eq!(r, Encoder::Software);
        assert!(cell.get().is_none());
    }

    #[test]
    fn parses_progress_lines() {
        assert_eq!(parse_progress_us("out_time_us=1234567"), Some(1_234_567));
        assert_eq!(parse_progress_us("out_time_us=N/A"), None);
        assert_eq!(parse_progress_us("out_time_us=-9223372036854775807"), None);
        assert_eq!(parse_progress_us("out_time_ms=1234567"), None);
        assert_eq!(parse_progress_us("progress=continue"), None);
        assert_eq!(parse_progress_us("garbage"), None);
    }
}
