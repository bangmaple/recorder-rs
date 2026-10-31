//! Pause for the ffmpeg engine: each pause ends the running part, each resume starts the next one, stop joins the parts
//! with `concat -c copy`. Part 1 is the final file name, so a crash while paused still leaves a playable recording.

use super::Recorder;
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
pub fn concat_list(parts: &[PathBuf]) -> String {
    parts.iter().map(|p| format!("file '{}'\n", p.to_string_lossy().replace('\'', r"'\''"))).collect()
}

pub fn concat_args(list: &Path, out: &Path) -> Vec<String> {
    let mut a: Vec<String> = ["-hide_banner", "-f", "concat", "-safe", "0", "-i"].map(String::from).into();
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

/// Parts left by a crash or a kill while paused become visible `<name> (part k).<ext>` files; nothing is overwritten.
/// One folder, not recursive. Returns (from, to) for every rename done.
pub fn sweep_orphans(dir: &Path) -> Vec<(PathBuf, PathBuf)> {
    let mut done = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else { return done };
    for e in rd.flatten().take(100_000) {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some((stem, k, ext)) = orphan(&name) else { continue };
        if !e.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        let to = dir.join(format!("{stem} (part {k}).{ext}"));
        if !to.exists() && std::fs::rename(e.path(), &to).is_ok() {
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
/// Runs `concat` from a list file into an output file.
pub type Join = Box<dyn Fn(&Path, &Path) -> Result<(), String> + Send>;

/// Joins `parts` into `parts[0]`. Parts are deleted only after the joined file exists, holds at least 90 % of their
/// bytes and replaced part 1. On failure parts 2.. are renamed `<stem> (k).<ext>` and the error says so.
pub fn join_parts(parts: &[PathBuf], join: &dyn Fn(&Path, &Path) -> Result<(), String>) -> Result<(), String> {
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
    let r = std::fs::write(&list, concat_list(&parts))
        .map_err(|e| format!("cannot write the list: {e}"))
        .and_then(|_| join(&list, &out))
        .and_then(|_| {
            let n = len(&out);
            if n == 0 || n < sum / 10 * 9 {
                return Err(format!("joined file too small ({n} of {sum} bytes)"));
            }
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
            for (p, to) in parts[1..].iter().zip(fallback_names(base, parts.len())) {
                if !to.exists() {
                    let _ = std::fs::rename(p, to);
                }
            }
            Err(crate::i18n::trf("Saved as {0} parts (joining failed: {1})", &[&parts.len(), &e]))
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
}

impl Segmented {
    pub fn new(first: Box<dyn Recorder>, base: &Path, start: StartPart, join: Join) -> Segmented {
        Segmented { info: first.info(), parts: vec![base.to_path_buf()], cur: Some(first), start, join, dropped: Arc::default() }
    }

    fn end_part(&mut self) -> Result<(), String> {
        let Some(r) = self.cur.take() else { return Ok(()) };
        if r.dropped_flag().is_some_and(|d| d.load(Ordering::SeqCst)) {
            self.dropped.store(true, Ordering::SeqCst);
        }
        r.stop()
    }
}

impl Recorder for Segmented {
    fn stop(mut self: Box<Self>) -> Result<(), String> {
        let last = self.end_part();
        join_parts(&self.parts, &self.join)?;
        last
    }

    /// Paused counts as alive: nothing is running that could die.
    fn alive(&self) -> bool {
        self.cur.as_ref().is_none_or(|r| r.alive())
    }

    fn info(&self) -> String {
        self.info.clone()
    }

    fn dropped_flag(&self) -> Option<Arc<AtomicBool>> {
        Some(self.dropped.clone())
    }

    fn pause(&mut self) -> Result<(), String> {
        self.end_part()
    }

    fn resume(&mut self) -> Result<(), String> {
        if self.cur.is_some() {
            return Ok(());
        }
        let p = part_path(&self.parts[0], self.parts.len() as u32 + 1);
        match (self.start)(&p) {
            Ok(r) => {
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
        assert_eq!(concat_list(&parts), "file 'C:\\v\\it'\\''s\\ü 名.mp4'\nfile 'C:\\v\\a\\\\b.seg2.part.mp4'\n");
    }

    #[test]
    fn concat_args_exact() {
        assert_eq!(
            concat_args(Path::new(r"C:\t\l.txt"), Path::new(r"C:\v\o.mp4")).join(" "),
            r"-hide_banner -f concat -safe 0 -i C:\t\l.txt -c copy -movflags +faststart C:\v\o.mp4"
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
        let join: Join = Box::new(move |list, out| {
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
        let seg = Segmented::new(Box::new(Part(base.clone(), stops.clone())), &base, start, join);
        (seg, stops, base)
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
        let e = Box::new(seg).stop().unwrap_err();
        assert_eq!(e, "Saved as 3 parts (joining failed: No space left on device)");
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
        let e = join_parts(&[base.clone(), part_path(&base, 2)], &|_, out| std::fs::write(out, b"x").map_err(|e| e.to_string())).unwrap_err();
        assert!(e.starts_with("Saved as 2 parts (joining failed: joined file too small"), "{e}");
        assert_eq!(std::fs::read(d.join("rec (2).mp4")).unwrap(), b"bbbbbbbbbb");
        let _ = std::fs::remove_dir_all(&d);
    }
}
