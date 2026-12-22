//! Pause for the ffmpeg engine: each pause ends the running part, each resume starts the next one, stop joins the parts
//! with `concat -c copy`. Part 1 is the final file name, so a crash while paused still leaves a playable recording.

use super::{Recorder, Warning};
use crate::audio::capture::MIC_FALLBACK_NOTE;
use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// k = 1 is `base` itself; k >= 2 is `<stem>.seg<k>.part.<ext>` (hidden from listings and MCP like every `.part.` file).
pub fn part_path(base: &Path, k: u32) -> PathBuf {
    if k <= 1 {
        return base.to_path_buf();
    }
    let (stem, ext) = stem_ext(base);
    base.with_file_name(format!("{stem}.seg{k}.part.{ext}"))
}

fn stem_ext(base: &Path) -> (String, String) {
    let stem = base.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = base.extension().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    (stem, ext)
}

/// The concat demuxer list: one `file '<abs path>'` per part; inside single quotes only `'` is special (`'\''`).
/// A path with a line break would end its `file` line early and splice in another directive: refused.
pub fn concat_list(parts: &[PathBuf]) -> Result<String, String> {
    if parts.iter().any(|p| p.to_string_lossy().contains(['\n', '\r'])) {
        return Err("a part path holds a line break".into());
    }
    Ok(parts.iter().map(|p| format!("file '{}'\n", p.to_string_lossy().replace('\'', r"'\''"))).collect())
}

/// The first concat stderr line that reports an error: ffmpeg can exit 0 after dropping a damaged part.
pub fn stderr_error(lines: &[String]) -> Option<String> {
    // the concat runs with `-v error`; the banner prefixes are skipped defensively (they echo the user's paths)
    lines.iter().find(|l| !["Input #", "Output #", "Stream #", "  Metadata", "  Duration"].iter().any(|p| l.starts_with(p)) && (l.contains("Error") || l.contains("error"))).cloned()
}

/// ffprobe facts of a file with the editor's ffprobe (30 s bound, killed on timeout); Ok(None) when ffprobe is
/// missing or timed out, so the caller falls back to the size rule.
pub fn probe_facts(p: &Path) -> Result<Option<Facts>, String> {
    match crate::editor::probe::probe_lenient(p) {
        Ok(m) => Ok(Some(Facts { secs: m.duration_s, streams: (m.vcodec, m.acodec) })),
        Err(e) if e.ends_with("not found on PATH") || e == "ffprobe timed out" || e.starts_with("cannot start ffprobe") => Ok(None),
        Err(e) => Err(e),
    }
}

/// 600 s plus 1 s per 20 MB of parts: a copy of hours of 4K must not be killed half way.
pub fn concat_timeout(bytes: u64) -> std::time::Duration {
    std::time::Duration::from_secs(600 + bytes / 20_000_000)
}

/// Joined file vs its parts: duration at least the parts' sum minus min(0.25 + 0.1 s per part, 2 s) and the same streams as part 1.
/// Without ffprobe (missing or timed out): at least 98 % of the parts' bytes.
fn verify(out: &Path, parts: &[PathBuf], sum: u64, probe: &dyn Fn(&Path) -> Result<Option<Facts>, String>) -> Result<(), String> {
    let facts: Option<Vec<Facts>> = parts.iter().map(|p| probe(p)).collect::<Result<_, _>>()?;
    match (facts, probe(out)?) {
        (Some(f), Some(j)) => {
            let total: f64 = f.iter().map(|f| f.secs).sum();
            if j.secs < total - (0.25 + 0.1 * f.len() as f64).min(2.0) {
                return Err(format!("joined file too short ({:.1} of {total:.1} s)", j.secs));
            }
            if j.streams != f[0].streams {
                return Err("joined file lost a stream".into());
            }
            Ok(())
        }
        _ => {
            let n = len(out);
            if n == 0 || (n as u128) * 100 < sum as u128 * 98 { Err(format!("joined file too small ({n} of {sum} bytes)")) } else { Ok(()) }
        }
    }
}

pub fn concat_args(list: &Path, out: &Path) -> Vec<String> {
    let mut a: Vec<String> = ["-hide_banner", "-v", "error", "-f", "concat", "-safe", "0", "-i"].map(String::from).into();
    a.push(list.to_string_lossy().into_owned());
    a.extend(["-c", "copy", "-movflags", "+faststart"].map(String::from));
    a.push(out.to_string_lossy().into_owned());
    a
}

/// Names for parts 2..=n when joining failed: `<stem> (2).<ext>`, `<stem> (3).<ext>`, …
pub fn fallback_names(base: &Path, n: usize) -> Vec<PathBuf> {
    let (stem, ext) = stem_ext(base);
    (2..=n).map(|k| base.with_file_name(format!("{stem} ({k}).{ext}"))).collect()
}

/// `<stem>.seg<k>.part.(mp4|m4a)` -> (stem, k, ext); only names this app writes.
fn orphan(name: &str) -> Option<(&str, u32, &str)> {
    let (rest, ext) = name.rsplit_once('.')?;
    let ext_ok = ext.eq_ignore_ascii_case("mp4") || ext.eq_ignore_ascii_case("m4a");
    let rest = rest.strip_suffix(".part")?;
    let (stem, seg) = rest.rsplit_once(".seg")?;
    let k: u32 = seg.parse().ok().filter(|k| *k >= 2 && seg.bytes().all(|b| b.is_ascii_digit()))?;
    (ext_ok && !stem.is_empty()).then_some((stem, k, ext))
}

/// `<stem>.live.part.lock` is held locked (an OS advisory lock, dropped by the kernel when the process dies) for as long
/// as a recording has parts, so another instance's sweep leaves its files alone. It sits next to the parts, so every
/// app and environment that sees them sees it. Released recorder-rs builds neither take nor test it.
const LIVE: &str = ".live.part.lock";

fn live_path(dir: &Path, stem: &str) -> PathBuf {
    dir.join(format!("{stem}{LIVE}"))
}

/// Unlocks on drop, not only on close: a child being spawned on another thread holds a copy of the descriptor until it
/// execs, which would keep the lock a moment longer.
struct Live(File);

impl Drop for Live {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// None when the filesystem cannot lock: the recording goes on unprotected, and no file is left to claim otherwise.
fn hold_live(base: &Path) -> Option<Live> {
    let path = live_path(base.parent()?, &stem_ext(base).0);
    let f = File::options().write(true).create(true).truncate(false).open(&path).ok()?;
    if f.try_lock().is_err() {
        let _ = std::fs::remove_file(path);
        return None;
    }
    Some(Live(f))
}

fn is_live(dir: &Path, stem: &str) -> bool {
    // `Live` unlocks on drop: a lock taken by this probe must not outlive it in a child that is being spawned
    File::open(live_path(dir, stem)).map(Live).is_ok_and(|f| matches!(f.0.try_lock(), Err(TryLockError::WouldBlock)))
}

/// A list `<stem>.concat.part.txt` always; a join `<stem>.joined.part.(mp4|m4a)` only when `<stem>.<ext>` exists
/// and is larger (else the join may be the one full copy).
fn leftover(dir: &Path, name: &str) -> bool {
    if let Some(stem) = name.strip_suffix(".concat.part.txt").filter(|s| !s.is_empty()) {
        return !is_live(dir, stem);
    }
    let Some((rest, ext)) = name.rsplit_once('.') else { return false };
    let Some(stem) = rest.strip_suffix(".joined.part").filter(|s| !s.is_empty()) else { return false };
    if !(ext.eq_ignore_ascii_case("mp4") || ext.eq_ignore_ascii_case("m4a")) || is_live(dir, stem) {
        return false;
    }
    std::fs::metadata(dir.join(format!("{stem}.{ext}"))).is_ok_and(|m| m.is_file() && m.len() > len(&dir.join(name)))
}

/// Parts left by a crash or a kill while paused become visible `<name> (part k).<ext>` files; nothing is overwritten.
/// One folder, not recursive. Returns (from, to) for every rename done.
pub fn sweep_orphans(dir: &Path) -> Vec<(PathBuf, PathBuf)> {
    let mut done = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else { return done };
    for e in rd.flatten().take(100_000) {
        let name = e.file_name().to_string_lossy().into_owned();
        if !e.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        // a lock nobody holds is left by a crash
        if leftover(dir, &name) || name.strip_suffix(LIVE).is_some_and(|s| !is_live(dir, s)) {
            let _ = std::fs::remove_file(e.path());
            continue;
        }
        let Some((stem, k, ext)) = orphan(&name) else { continue };
        let to = dir.join(format!("{stem} (part {k}).{ext}"));
        if !is_live(dir, stem) && !to.exists() && std::fs::rename(e.path(), &to).is_ok() {
            done.push((e.path(), to));
        }
    }
    done
}

fn len(p: &Path) -> u64 {
    std::fs::metadata(p).map(|m| m.len()).unwrap_or(0)
}

/// Starts one part into the given path.
pub type StartPart = Box<dyn Fn(&Path) -> Result<Box<dyn Recorder>, String> + Send>;
/// Runs `concat` from a list file into an output file; the u64 is the parts' total bytes (sizes the timeout).
pub type Join = Box<dyn Fn(&Path, &Path, u64) -> Result<(), String> + Send>;
/// Duration and stream set of a file; Ok(None) = ffprobe unavailable or timed out.
pub type Probe = Box<dyn Fn(&Path) -> Result<Option<Facts>, String> + Send>;

#[derive(Clone, Debug, PartialEq)]
pub struct Facts {
    pub secs: f64,
    /// (video codec or "", audio codec)
    pub streams: (String, Option<String>),
}

/// Joins `parts` into `parts[0]`. Parts are deleted only after `verify` accepted the joined file and it replaced
/// part 1. On failure parts 2.. are renamed `<stem> (k).<ext>` and the error says so.
pub fn join_parts(
    parts: &[PathBuf],
    join: &dyn Fn(&Path, &Path, u64) -> Result<(), String>,
    probe: &dyn Fn(&Path) -> Result<Option<Facts>, String>,
) -> Result<(), String> {
    // a part that never got a byte (a resume that failed at once) is no footage
    let parts: Vec<PathBuf> = parts
        .iter()
        .enumerate()
        .filter(|(i, p)| {
            let keep = *i == 0 || len(p) > 0;
            if !keep {
                let _ = std::fs::remove_file(p);
            }
            keep
        })
        .map(|(_, p)| p.clone())
        .collect();
    if parts.len() <= 1 {
        return Ok(());
    }
    let base = &parts[0];
    let (stem, ext) = stem_ext(base);
    let out = base.with_file_name(format!("{stem}.joined.part.{ext}"));
    // next to the parts: unique per recording, and our own confined name
    let list = base.with_file_name(format!("{stem}.concat.part.txt"));
    let _ = std::fs::remove_file(&out);
    let sum: u64 = parts.iter().map(|p| len(p)).sum();
    let r = concat_list(&parts).and_then(|l| std::fs::write(&list, l).map_err(|e| e.to_string()))
        .map_err(|e| format!("cannot write the list: {e}"))
        .and_then(|_| join(&list, &out, sum))
        .and_then(|_| verify(&out, &parts, sum, probe))
        .and_then(|_| {
            std::fs::rename(&out, base).map_err(|e| format!("cannot replace the first part: {e}"))
        });
    let _ = std::fs::remove_file(&list);
    match r {
        Ok(()) => {
            for p in &parts[1..] {
                let _ = std::fs::remove_file(p);
            }
            Ok(())
        }
        Err(e) => {
            let _ = std::fs::remove_file(&out);
            // a part whose visible name is taken stays hidden (never deleted); the next start's sweep shows it
            let mut shown = 1;
            let mut hidden = Vec::new();
            for (p, to) in parts[1..].iter().zip(fallback_names(base, parts.len())) {
                if !to.exists() && std::fs::rename(p, to).is_ok() {
                    shown += 1;
                } else {
                    hidden.push(p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
                }
            }
            let mut msg = crate::i18n::trf("Saved as {0} parts (joining failed: {1})", &[&shown, &e]);
            if !hidden.is_empty() {
                let names = hidden.join(", ");
                let note = if hidden.len() == 1 { crate::i18n::trf("1 part kept as {0}", &[&names]) } else { crate::i18n::trf("{0} parts kept as {1}", &[&hidden.len(), &names]) };
                msg = format!("{msg}. {note}");
            }
            Err(msg)
        }
    }
}

/// A recording made of parts; pause/resume switch parts, stop joins them.
pub struct Segmented {
    parts: Vec<PathBuf>,
    cur: Option<Box<dyn Recorder>>,
    start: StartPart,
    join: Join,
    info: String,
    dropped: Arc<AtomicBool>,
    lagged: Arc<AtomicBool>,
    warning: Warning,
    /// A resumed part fell back to the default microphone although the first one did not.
    mic_lost: bool,
    probe: Probe,
    /// Why the running part could not be ended for a pause: the recording is over, and `stop` says so.
    failed: Option<String>,
    /// Held from the first resume (before it there is no part to protect) until the parts are joined.
    live: Option<Live>,
}

impl Segmented {
    pub fn new(first: Box<dyn Recorder>, base: &Path, start: StartPart, join: Join) -> Segmented {
        Segmented { info: first.info(), parts: vec![base.to_path_buf()], cur: Some(first), start, join, dropped: Arc::default(), lagged: Arc::default(), warning: Arc::default(), mic_lost: false, probe: Box::new(probe_facts), live: None, failed: None }
    }

    fn end_part(&mut self) -> Result<(), String> {
        let Some(r) = self.cur.take() else { return Ok(()) };
        if r.lag_flag().is_some_and(|d| d.load(Ordering::SeqCst)) {
            self.lagged.store(true, Ordering::SeqCst);
        }
        if r.dropped_flag().is_some_and(|d| d.load(Ordering::SeqCst)) {
            self.dropped.store(true, Ordering::SeqCst);
        }
        r.stop()
    }
}

impl Recorder for Segmented {
    fn stop(mut self: Box<Self>) -> Result<(), String> {
        let mut last = self.end_part();
        if let Some(e) = self.failed.take() {
            last = Err(e);
        }
        let missing = self.parts.iter().skip(1).filter(|p| matches!(p.try_exists(), Ok(false))).count();
        // a failed join kept every part on disk: a warning, not a failed recording
        let mut warn = join_parts(&self.parts, &self.join, &self.probe).err();
        if missing > 0 {
            let m = crate::i18n::trf("Parts missing from the saved recording: {0}", &[&missing]);
            warn = Some(warn.map_or(m.clone(), |w| format!("{w}. {m}")));
        }
        if self.mic_lost {
            // last, so that the finished card can tell it from a recording in parts
            let m = crate::i18n::tr(MIC_FALLBACK_NOTE);
            warn = Some(warn.map_or(m.to_string(), |w| format!("{w} · {m}")));
        }
        if let Some(w) = warn {
            *self.warning.lock().unwrap_or_else(|e| e.into_inner()) = Some(w);
        }
        if self.live.take().is_some() {
            let _ = std::fs::remove_file(live_path(self.parts[0].parent().unwrap_or(Path::new("")), &stem_ext(&self.parts[0]).0));
        }
        last
    }

    /// Paused counts as alive: nothing is running that could die.
    fn alive(&self) -> bool {
        self.failed.is_none() && self.cur.as_ref().is_none_or(|r| r.alive())
    }

    fn info(&self) -> String {
        self.info.clone()
    }

    fn dropped_flag(&self) -> Option<Arc<AtomicBool>> {
        Some(self.dropped.clone())
    }

    fn lag_flag(&self) -> Option<Arc<AtomicBool>> {
        Some(self.lagged.clone())
    }

    fn warning_slot(&self) -> Option<Warning> {
        Some(self.warning.clone())
    }

    fn pause(&mut self) -> Result<(), String> {
        // an encoder that already died shows here too, as the exit status its stop reports
        self.end_part().inspect_err(|e| self.failed = Some(e.clone()))
    }

    fn resume(&mut self) -> Result<(), String> {
        if let Some(e) = &self.failed {
            return Err(e.clone());
        }
        if self.cur.is_some() {
            return Ok(());
        }
        // before the part exists, so no sweep can see it unlocked
        if self.live.is_none() {
            self.live = hold_live(&self.parts[0]);
        }
        // never write over a file already there (a leftover of an earlier run): the next free k
        let mut k = self.parts.len() as u32 + 1;
        while part_path(&self.parts[0], k).exists() {
            k += 1;
        }
        let p = part_path(&self.parts[0], k);
        match (self.start)(&p) {
            Ok(r) => {
                let note = crate::i18n::tr(MIC_FALLBACK_NOTE);
                self.mic_lost |= !self.info.contains(&*note) && r.info().contains(&*note);
                self.cur = Some(r);
                self.parts.push(p);
                Ok(())
            }
            Err(e) => {
                let _ = std::fs::remove_file(&p);
                Err(e)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn tmp(tag: &str) -> PathBuf {
        static N: AtomicUsize = AtomicUsize::new(0);
        let d = std::env::temp_dir().join(format!("seg-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn part_path_naming() {
        let b = Path::new(r"C:\v\rec_1.mp4");
        assert_eq!(part_path(b, 1), b);
        assert_eq!(part_path(b, 2), Path::new(r"C:\v\rec_1.seg2.part.mp4"));
        assert_eq!(part_path(Path::new(r"C:\v\audio_1.m4a"), 12), Path::new(r"C:\v\audio_1.seg12.part.m4a"));
    }

    #[test]
    fn concat_list_escaping() {
        let parts = [PathBuf::from(r"C:\v\it's\ü 名.mp4"), PathBuf::from(r"C:\v\a\\b.seg2.part.mp4")];
        assert_eq!(concat_list(&parts).unwrap(), "file 'C:\\v\\it'\\''s\\ü 名.mp4'\nfile 'C:\\v\\a\\\\b.seg2.part.mp4'\n");
    }

    #[test]
    fn concat_args_exact() {
        assert_eq!(
            concat_args(Path::new(r"C:\t\l.txt"), Path::new(r"C:\v\o.mp4")).join(" "),
            r"-hide_banner -v error -f concat -safe 0 -i C:\t\l.txt -c copy -movflags +faststart C:\v\o.mp4"
        );
    }

    #[test]
    fn fallback_names_numbering() {
        let b = Path::new(r"C:\v\rec.mp4");
        assert_eq!(fallback_names(b, 3), [PathBuf::from(r"C:\v\rec (2).mp4"), PathBuf::from(r"C:\v\rec (3).mp4")]);
        assert!(fallback_names(b, 1).is_empty());
    }

    #[test]
    fn crash_sweep_renames_orphan_parts_visible() {
        let d = tmp("sweep");
        for n in ["rec.mp4", "rec.seg2.part.mp4", "a.seg3.part.m4a", "x.part.mp4", "y.seg1.part.mp4", "z.segx.part.mp4", "w.seg2.part.mkv", "taken.seg2.part.mp4", "taken (part 2).mp4"] {
            std::fs::write(d.join(n), b"x").unwrap();
        }
        let mut got: Vec<String> = sweep_orphans(&d).into_iter().map(|(_, to)| to.file_name().unwrap().to_string_lossy().into_owned()).collect();
        got.sort();
        assert_eq!(got, ["a (part 3).m4a", "rec (part 2).mp4"]);
        for n in ["x.part.mp4", "y.seg1.part.mp4", "z.segx.part.mp4", "w.seg2.part.mkv", "taken.seg2.part.mp4", "taken (part 2).mp4", "rec.mp4"] {
            assert!(d.join(n).exists(), "{n} must stay untouched");
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A part that writes `bytes` into its file at start.
    struct Part(PathBuf, Arc<AtomicUsize>);
    impl Recorder for Part {
        fn stop(self: Box<Self>) -> Result<(), String> {
            self.1.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        fn alive(&self) -> bool {
            true
        }
        fn info(&self) -> String {
            format!("part {}", self.0.display())
        }
    }

    fn rig(d: &Path, join_ok: bool) -> (Segmented, Arc<AtomicUsize>, PathBuf) {
        let stops = Arc::new(AtomicUsize::new(0));
        let base = d.join("rec.mp4");
        std::fs::write(&base, b"one").unwrap();
        let s2 = stops.clone();
        let start: StartPart = Box::new(move |p| {
            std::fs::write(p, b"two").unwrap();
            Ok(Box::new(Part(p.to_path_buf(), s2.clone())) as Box<dyn Recorder>)
        });
        let join: Join = Box::new(move |list, out, _| {
            let l = std::fs::read_to_string(list).unwrap();
            assert_eq!(l.lines().count(), 3, "{l}");
            if join_ok {
                std::fs::write(out, b"onetwotwo").unwrap();
                Ok(())
            } else {
                std::fs::write(out, b"half").unwrap();
                Err("No space left on device".into())
            }
        });
        let mut seg = Segmented::new(Box::new(Part(base.clone(), stops.clone())), &base, start, join);
        seg.probe = Box::new(|_| Ok(None));
        (seg, stops, base)
    }

    /// ffmpeg died under the recording: stopping the part reports its exit.
    struct Dead;
    impl Recorder for Dead {
        fn stop(self: Box<Self>) -> Result<(), String> {
            Err("ffmpeg exited with signal 9".into())
        }
        fn alive(&self) -> bool {
            false
        }
        fn info(&self) -> String {
            String::new()
        }
    }

    #[test]
    fn pausing_a_dead_encoder_is_reported_not_shown_as_recording() {
        let d = tmp("dead");
        let base = d.join("rec.mp4");
        std::fs::write(&base, b"one").unwrap();
        let start: StartPart = Box::new(|_| panic!("a dead recording is not resumed"));
        let mut seg = Segmented::new(Box::new(Dead), &base, start, Box::new(|_, _, _| Ok(())));
        assert!(seg.pause().unwrap_err().contains("signal 9"));
        assert!(!seg.alive(), "the tick must take the stop path");
        assert!(seg.resume().is_err());
        assert!(Box::new(seg).stop().unwrap_err().contains("signal 9"), "stop says why, not \"Saved\"");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn segment_state_machine() {
        let d = tmp("sm");
        let (mut seg, stops, base) = rig(&d, true);
        seg.pause().unwrap();
        seg.pause().unwrap(); // double pause: no-op
        assert_eq!(stops.load(Ordering::SeqCst), 1);
        assert!(seg.alive(), "paused is alive");
        seg.resume().unwrap();
        seg.resume().unwrap(); // double resume: no-op
        seg.pause().unwrap();
        seg.resume().unwrap();
        assert_eq!(seg.parts.len(), 3);
        Box::new(seg).stop().unwrap();
        assert_eq!(stops.load(Ordering::SeqCst), 3);
        assert_eq!(std::fs::read(&base).unwrap(), b"onetwotwo");
        let names: Vec<_> = std::fs::read_dir(&d).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(names, ["rec.mp4"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn stop_while_paused_joins_parts() {
        let d = tmp("sp");
        let (mut seg, _, base) = rig(&d, true);
        seg.pause().unwrap();
        seg.resume().unwrap();
        seg.pause().unwrap();
        seg.resume().unwrap();
        seg.pause().unwrap();
        Box::new(seg).stop().unwrap();
        assert_eq!(std::fs::read(&base).unwrap(), b"onetwotwo");
        assert!(!part_path(&base, 2).exists() && !part_path(&base, 3).exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn concat_failure_keeps_numbered_parts() {
        let d = tmp("cf");
        let (mut seg, _, base) = rig(&d, false);
        seg.pause().unwrap();
        seg.resume().unwrap();
        seg.pause().unwrap();
        seg.resume().unwrap();
        let warn = seg.warning_slot().unwrap();
        Box::new(seg).stop().unwrap();
        assert_eq!(warn.lock().unwrap().as_deref(), Some("Saved as 3 parts (joining failed: No space left on device)"));
        assert_eq!(std::fs::read(&base).unwrap(), b"one");
        assert_eq!(std::fs::read(d.join("rec (2).mp4")).unwrap(), b"two");
        assert_eq!(std::fs::read(d.join("rec (3).mp4")).unwrap(), b"two");
        assert!(!d.join("rec.joined.part.mp4").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn too_small_join_is_a_failure_and_keeps_parts() {
        let d = tmp("small");
        let base = d.join("rec.mp4");
        std::fs::write(&base, b"aaaaaaaaaa").unwrap();
        std::fs::write(part_path(&base, 2), b"bbbbbbbbbb").unwrap();
        let e = join_parts(&[base.clone(), part_path(&base, 2)], &|_, out, _| std::fs::write(out, b"x").map_err(|e| e.to_string()), &|_| Ok(None)).unwrap_err();
        assert!(e.starts_with("Saved as 2 parts (joining failed: joined file too small"), "{e}");
        assert_eq!(std::fs::read(d.join("rec (2).mp4")).unwrap(), b"bbbbbbbbbb");
        let _ = std::fs::remove_dir_all(&d);
    }

    fn probe_by_len(p: &Path) -> Result<Option<Facts>, String> {
        Ok(Some(Facts { secs: len(p) as f64 / 100.0, streams: ("h264".into(), Some("aac".into())) }))
    }

    /// 3 parts: 4600 + 4600 + 800 bytes (part 3 = 8 %); 1 byte = 10 ms in the stub probe.
    fn three(d: &Path) -> Vec<PathBuf> {
        let base = d.join("rec.mp4");
        let parts: Vec<PathBuf> = (1..=3).map(|k| part_path(&base, k)).collect();
        for (p, n) in parts.iter().zip([4600, 4600, 800]) {
            std::fs::write(p, vec![b'x'; n]).unwrap();
        }
        parts
    }

    fn write_frac(pct: usize) -> impl Fn(&Path, &Path, u64) -> Result<(), String> {
        write_permille(pct * 10)
    }

    fn write_permille(pm: usize) -> impl Fn(&Path, &Path, u64) -> Result<(), String> {
        move |_, out, sum| std::fs::write(out, vec![b'j'; sum as usize * pm / 1000]).map_err(|e| e.to_string())
    }

    #[test]
    fn truncated_join_that_drops_the_last_part_fails_and_keeps_it() {
        let d = tmp("trunc");
        let parts = three(&d);
        let e = join_parts(&parts, &write_frac(95), &probe_by_len).unwrap_err();
        assert!(e.starts_with("Saved as 3 parts (joining failed: "), "{e}");
        assert_eq!(std::fs::read(d.join("rec (3).mp4")).unwrap().len(), 800, "the end of the recording survives");
        assert_eq!(std::fs::read(&parts[0]).unwrap().len(), 4600);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn truncated_join_fails_on_the_size_rule_when_ffprobe_is_missing() {
        let d = tmp("trunc98");
        let parts = three(&d);
        let e = join_parts(&parts, &write_frac(95), &|_| Ok(None)).unwrap_err();
        assert!(e.contains("joining failed"), "{e}");
        assert!(d.join("rec (3).mp4").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn good_join_passes_with_probe_and_with_size_rule() {
        for (tag, no_probe) in [("good", false), ("good98", true)] {
            let d = tmp(tag);
            let parts = three(&d);
            let probe = move |p: &Path| if no_probe { Ok(None) } else { probe_by_len(p) };
            // a real join is a little smaller than the parts (header-only delta): 99.9 %
            join_parts(&parts, &write_permille(999), &probe).unwrap();
            assert_eq!(std::fs::read(&parts[0]).unwrap().len(), 9990);
            assert!(!parts[1].exists() && !parts[2].exists());
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    #[test]
    fn join_at_97_percent_without_probe_fails_and_keeps_parts() {
        let d = tmp("size97");
        let parts = three(&d);
        let e = join_parts(&parts, &write_permille(970), &|_| Ok(None)).unwrap_err();
        assert!(e.starts_with("Saved as 3 parts (joining failed: joined file too small"), "{e}");
        assert_eq!(std::fs::read(&parts[0]).unwrap().len(), 4600);
        assert_eq!(std::fs::read(d.join("rec (2).mp4")).unwrap().len(), 4600);
        assert_eq!(std::fs::read(d.join("rec (3).mp4")).unwrap().len(), 800);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn join_with_a_different_stream_set_fails() {
        let d = tmp("streams");
        let parts = three(&d);
        let out_name = d.join("rec.joined.part.mp4");
        let probe = move |p: &Path| {
            let mut f = probe_by_len(p)?.unwrap();
            if p == out_name {
                f.streams.1 = None; // the audio got lost
            }
            Ok(Some(f))
        };
        assert!(join_parts(&parts, &write_frac(100), &probe).is_err());
        assert!(d.join("rec (3).mp4").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn concat_stderr_error_line_is_a_failure() {
        assert!(stderr_error(&["[mov @ 0x1] Error during demuxing: Invalid data".into()]).is_some());
        assert!(stderr_error(&["[concat @ 0x2] error reading header".into()]).is_some());
        assert!(stderr_error(&["frame=  10 fps=0.0".into(), "Stream mapping:".into()]).is_none());
    }

    #[test]
    fn echoed_input_line_with_error_in_the_path_is_not_an_error() {
        let echo = r"Input #0, concat, from 'C:\Videos\errors\x.concat.part.txt':".to_string();
        assert_eq!(stderr_error(&[echo, "  Metadata:".into(), "  Duration: N/A, start: 0.0".into(), "  Stream #0:0: Video: h264".into()]), None);
        assert!(stderr_error(&["[mov,mp4,m4a,3gp,3g2,mj2 @ 0x1] Error reading".into()]).is_some());
    }

    /// n parts of 10 s each; the joined file lacks `loss` seconds.
    fn join_loss(n: usize, loss: f64) -> Result<(), String> {
        let d = tmp("tol");
        let base = d.join("rec.mp4");
        let parts: Vec<PathBuf> = (1..=n as u32).map(|k| part_path(&base, k)).collect();
        for p in &parts {
            std::fs::write(p, b"x").unwrap();
        }
        let out = d.join("rec.joined.part.mp4");
        let probe = move |p: &Path| {
            let secs = if p == out { 10.0 * n as f64 - loss } else { 10.0 };
            Ok(Some(Facts { secs, streams: ("h264".into(), Some("aac".into())) }))
        };
        let r = join_parts(&parts, &|_, o, _| std::fs::write(o, b"x").map_err(|e| e.to_string()), &probe);
        let _ = std::fs::remove_dir_all(&d);
        r
    }

    #[test]
    fn duration_tolerance_is_total_and_capped() {
        assert!(join_loss(2, 0.4).is_ok() && join_loss(2, 0.5).is_err());
        assert!(join_loss(20, 1.9).is_ok() && join_loss(20, 2.1).is_err());
        assert!(join_loss(100, 1.9).is_ok() && join_loss(100, 2.1).is_err());
        assert!(join_loss(3, 3.0).is_err());
    }

    #[test]
    fn concat_timeout_scales_with_bytes() {
        assert_eq!(concat_timeout(0).as_secs(), 600);
        assert_eq!(concat_timeout(20_000_000).as_secs(), 601);
        assert_eq!(concat_timeout(40_000_000_000).as_secs(), 2600);
    }

    #[test]
    fn failure_message_counts_only_renamed_parts() {
        let d = tmp("m1");
        let parts = three(&d);
        std::fs::write(d.join("rec (3).mp4"), b"user file").unwrap(); // a name already taken: part 3 stays hidden
        let e = join_parts(&parts, &|_, _, _| Err("boom".into()), &probe_by_len).unwrap_err();
        assert!(e.starts_with("Saved as 2 parts"), "{e}");
        assert!(e.ends_with("1 part kept as rec.seg3.part.mp4"), "{e}");
        assert_eq!(std::fs::read(d.join("rec (3).mp4")).unwrap(), b"user file");
        assert!(parts[2].exists(), "never deleted");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn concat_list_refuses_newlines() {
        assert!(concat_list(&[PathBuf::from("C:\\v\\a\nfile 'x'.mp4")]).is_err());
    }

    #[test]
    fn resume_skips_an_existing_part_name() {
        let d = tmp("m3");
        let (mut seg, _, base) = rig(&d, true);
        std::fs::write(part_path(&base, 2), b"stale").unwrap();
        seg.pause().unwrap();
        seg.resume().unwrap();
        assert_eq!(seg.parts[1], part_path(&base, 3));
        assert_eq!(std::fs::read(part_path(&base, 2)).unwrap(), b"stale");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn sweep_removes_our_leftovers_only() {
        let d = tmp("sweep2");
        let w = |n: &str, b: &[u8]| std::fs::write(d.join(n), b).unwrap();
        w("rec.mp4", b"0123456789");
        w("rec.joined.part.mp4", b"012"); // smaller than rec.mp4: a dead join
        w("rec.concat.part.txt", b"file");
        w("big.mp4", b"01");
        w("big.joined.part.mp4", b"0123456789"); // larger: might be the only full copy
        w("lone.joined.part.mp4", b"x"); // no base: keep
        w("my.joined.mp4", b"x");
        w("my.concat.txt", b"x");
        w("concat.part.txt", b"x");
        sweep_orphans(&d);
        for gone in ["rec.joined.part.mp4", "rec.concat.part.txt"] {
            assert!(!d.join(gone).exists(), "{gone}");
        }
        for kept in ["rec.mp4", "big.mp4", "big.joined.part.mp4", "lone.joined.part.mp4", "my.joined.mp4", "my.concat.txt", "concat.part.txt"] {
            assert!(d.join(kept).exists(), "{kept}");
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn failed_join_stop_is_ok_with_a_warning() {
        let d = tmp("i1");
        let (mut seg, _, base) = rig(&d, false);
        let warn = seg.warning_slot().unwrap();
        for _ in 0..2 {
            seg.pause().unwrap();
            seg.resume().unwrap();
        }
        Box::new(seg).stop().unwrap();
        assert_eq!(warn.lock().unwrap().as_deref(), Some("Saved as 3 parts (joining failed: No space left on device)"));
        assert_eq!(std::fs::read(&base).unwrap(), b"one");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Another instance's startup sweep (a separate lock handle) while this recording is live, then the same after a crash.
    #[test]
    fn sweep_leaves_a_live_recording_alone() {
        let d = tmp("live");
        let (mut seg, _, base) = rig(&d, true);
        seg.pause().unwrap();
        seg.resume().unwrap();
        // what stop's join writes: the sweep must not delete these under it either
        let (list, joined) = (d.join("rec.concat.part.txt"), d.join("rec.joined.part.mp4"));
        std::fs::write(&list, b"l").unwrap();
        std::fs::write(&joined, b"j").unwrap();
        assert_eq!(sweep_orphans(&d), []);
        assert!(part_path(&base, 2).exists() && list.exists() && joined.exists());
        drop(seg); // the process dies: the lock is released, the lock file stays
        assert_eq!(sweep_orphans(&d), [(part_path(&base, 2), d.join("rec (part 2).mp4"))]);
        let mut names: Vec<_> = std::fs::read_dir(&d).unwrap().flatten().map(|e| e.file_name()).collect();
        names.sort();
        assert_eq!(names, ["rec (part 2).mp4", "rec.mp4"], "no stale lock or leftovers");
        let _ = std::fs::remove_dir_all(&d);
    }

    struct Noted(String);
    impl Recorder for Noted {
        fn stop(self: Box<Self>) -> Result<(), String> {
            Ok(())
        }
        fn alive(&self) -> bool {
            true
        }
        fn info(&self) -> String {
            self.0.clone()
        }
    }

    #[test]
    fn a_mic_lost_while_paused_warns() {
        for (join_ok, first, want) in [
            (true, "part", Some(MIC_FALLBACK_NOTE.to_string())),
            (false, "part", Some(format!("Saved as 3 parts (joining failed: No space left on device) · {MIC_FALLBACK_NOTE}"))),
            // the start already said it
            (true, MIC_FALLBACK_NOTE, None),
        ] {
            let d = tmp("mic");
            let (mut seg, _, _) = rig(&d, join_ok);
            seg.info = first.into();
            seg.start = Box::new(|p| {
                std::fs::write(p, b"two").unwrap();
                Ok(Box::new(Noted(format!("part · {MIC_FALLBACK_NOTE}"))) as Box<dyn Recorder>)
            });
            let warn = seg.warning_slot().unwrap();
            for _ in 0..2 {
                seg.pause().unwrap();
                seg.resume().unwrap();
            }
            Box::new(seg).stop().unwrap();
            assert_eq!(*warn.lock().unwrap(), want);
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    #[test]
    fn a_missing_part_is_reported_at_stop() {
        let d = tmp("missing");
        let (mut seg, _, base) = rig(&d, true);
        for _ in 0..3 {
            seg.pause().unwrap();
            seg.resume().unwrap();
        }
        std::fs::remove_file(part_path(&base, 3)).unwrap();
        let warn = seg.warning_slot().unwrap();
        Box::new(seg).stop().unwrap();
        assert_eq!(warn.lock().unwrap().as_deref(), Some("Parts missing from the saved recording: 1"));
        let _ = std::fs::remove_dir_all(&d);
    }
}
