//! Edit session model: clips, kept segments, playhead and output drafts. Pure (no UI, no I/O); `to_project` hands the
//! result to the export engine.

use std::path::PathBuf;

use super::adjust::Adjustments;
use super::probe::MediaInfo;
use super::project::{self, Clip, EditProject, Output, SubtitleMode};
use crate::settings::{Codec, Quality};

/// Shortest kept part, in seconds.
const MIN_SEG: f64 = 0.1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubtitleChoice {
    Sidecar,
    Embed,
    Burn,
}

#[derive(Clone, Debug)]
struct ClipState {
    path: PathBuf,
    info: MediaInfo,
    /// Kept parts in source seconds: sorted, non-overlapping, each at least `MIN_SEG`, at least one.
    segs: Vec<(f64, f64)>,
}

impl ClipState {
    fn new(path: PathBuf, info: MediaInfo) -> Self {
        let segs = vec![(0.0, info.duration_s)];
        ClipState { path, info, segs }
    }
}

#[derive(Clone, Debug)]
pub struct Session {
    clips: Vec<ClipState>,
    selected: usize,
    playhead: f64,
    pub adjust: Adjustments,
    pub fps: Option<u32>,
    pub smooth_fps: bool,
    /// Target height; the width follows the first clip's aspect ratio.
    pub scale_height: Option<u32>,
    pub codec: Codec,
    pub quality: Quality,
    pub subtitles_after_export: Option<SubtitleChoice>,
}

impl Session {
    pub fn open(path: PathBuf, info: MediaInfo) -> Session {
        Session {
            clips: vec![ClipState::new(path, info)],
            selected: 0,
            playhead: 0.0,
            adjust: Adjustments::default(),
            fps: None,
            smooth_fps: false,
            scale_height: None,
            codec: Codec::Hevc,
            quality: Quality::Balanced,
            subtitles_after_export: None,
        }
    }

    fn cur(&self) -> &ClipState {
        // `clips` is never empty (open adds one, remove_clip keeps one) and `selected` is kept in range.
        &self.clips[self.selected]
    }

    fn cur_mut(&mut self) -> &mut ClipState {
        &mut self.clips[self.selected]
    }

    fn duration(&self) -> f64 {
        self.cur().info.duration_s
    }

    fn clamp_playhead(&mut self) {
        self.playhead = self.playhead.max(0.0).min(self.duration());
    }

    pub fn add_clip(&mut self, path: PathBuf, info: MediaInfo) {
        self.clips.push(ClipState::new(path, info));
    }

    pub fn remove_clip(&mut self, i: usize) -> Result<(), String> {
        if i >= self.clips.len() {
            return Err("No such clip".into());
        }
        if self.clips.len() == 1 {
            return Err("Keep at least one clip".into());
        }
        self.clips.remove(i);
        if i < self.selected {
            self.selected -= 1;
        }
        self.selected = self.selected.min(self.clips.len() - 1);
        self.clamp_playhead();
        Ok(())
    }

    pub fn move_clip(&mut self, from: usize, to: usize) {
        if from >= self.clips.len() {
            return;
        }
        let to = to.min(self.clips.len() - 1);
        let c = self.clips.remove(from);
        self.clips.insert(to, c);
        if self.selected == from {
            self.selected = to;
        } else if from < self.selected && self.selected <= to {
            self.selected -= 1;
        } else if to <= self.selected && self.selected < from {
            self.selected += 1;
        }
    }

    pub fn select(&mut self, i: usize) {
        if i < self.clips.len() {
            self.selected = i;
            self.clamp_playhead();
        }
    }

    pub fn selected(&self) -> usize {
        self.selected
    }

    pub fn clip_count(&self) -> usize {
        self.clips.len()
    }

    pub fn set_playhead(&mut self, t: f64) {
        self.playhead = t;
        self.clamp_playhead();
    }

    pub fn playhead(&self) -> f64 {
        self.playhead
    }

    pub fn split_at_playhead(&mut self) -> Result<(), String> {
        let p = self.playhead;
        let segs = &mut self.cur_mut().segs;
        let Some(i) = segs.iter().position(|&(s, e)| p - s >= MIN_SEG && e - p >= MIN_SEG) else {
            return Err("Nothing to split here".into());
        };
        let (s, e) = segs[i];
        segs[i] = (s, p);
        segs.insert(i + 1, (p, e));
        Ok(())
    }

    /// Drops kept part `i` (it becomes a gap).
    pub fn remove_segment(&mut self, i: usize) -> Result<(), String> {
        let segs = &mut self.cur_mut().segs;
        if i >= segs.len() {
            return Err("No such part".into());
        }
        if segs.len() == 1 {
            return Err("Keep at least one part".into());
        }
        segs.remove(i);
        Ok(())
    }

    /// Moves one edge of part `i` to `t`, clamped to keep the part at least `MIN_SEG` and clear of its neighbours.
    pub fn trim_segment(&mut self, i: usize, start_handle: bool, t: f64) {
        let dur = self.duration();
        let segs = &mut self.cur_mut().segs;
        let Some(&(s, e)) = segs.get(i) else {
            return;
        };
        if start_handle {
            let lo = if i > 0 { segs[i - 1].1 } else { 0.0 };
            segs[i].0 = t.max(lo).min(e - MIN_SEG);
        } else {
            let hi = segs.get(i + 1).map_or(dur, |n| n.0);
            segs[i].1 = t.min(hi).max(s + MIN_SEG);
        }
    }

    pub fn undo_cuts(&mut self) {
        let d = self.duration();
        self.cur_mut().segs = vec![(0.0, d)];
        self.clamp_playhead();
    }

    /// Kept parts of the selected clip as fractions (0..1) of its duration.
    pub fn segments_view(&self) -> Vec<(f64, f64)> {
        let d = self.duration();
        self.cur().segs.iter().map(|&(s, e)| (s / d, e / d)).collect()
    }

    pub fn kept_duration_s(&self) -> f64 {
        self.cur().segs.iter().map(|(s, e)| e - s).sum()
    }

    pub fn total_duration_s(&self) -> f64 {
        self.clips.iter().map(|c| c.segs.iter().map(|(s, e)| e - s).sum::<f64>()).sum()
    }

    pub fn to_project(&self) -> Result<EditProject, String> {
        let clips = self
            .clips
            .iter()
            .map(|c| {
                let whole = c.segs.len() == 1 && c.segs[0] == (0.0, c.info.duration_s);
                Clip {
                    path: c.path.clone(),
                    info: c.info.clone(),
                    segments: if whole { Vec::new() } else { c.segs.clone() },
                }
            })
            .collect();
        let first = &self.clips[0].info;
        let p = EditProject {
            clips,
            adjust: self.adjust.clone(),
            output: Output {
                fps: self.fps,
                smooth_fps: self.fps.is_some() && self.smooth_fps,
                scale: self.scale_height.map(|h| scale_for(h, first.width, first.height)),
                codec: self.codec,
                quality: self.quality,
                // Subtitles are a second pass on the finished export.
                subtitles: SubtitleMode::None,
            },
        };
        project::validate(&p)?;
        Ok(p)
    }
}

/// Width and height for a target `height` keeping the source aspect, both rounded down to even (min 2).
pub fn scale_for(height: u32, source_w: u32, source_h: u32) -> (u32, u32) {
    let w = if source_h == 0 {
        height
    } else {
        (f64::from(height) * f64::from(source_w) / f64::from(source_h)).round() as u32
    };
    ((w & !1).max(2), (height & !1).max(2))
}

/// `m:ss.t` under an hour, `h:mm:ss.t` from an hour; tenths are truncated.
pub fn format_time(t: f64) -> String {
    let t = if t.is_finite() && t > 0.0 { t } else { 0.0 };
    let tenths = (t * 10.0 + 1e-6) as u64;
    let (s, tenth) = (tenths / 10 % 60, tenths % 10);
    let (h, m) = (tenths / 36000, tenths / 600 % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}.{tenth}")
    } else {
        format!("{m}:{s:02}.{tenth}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(w: u32, h: u32, dur: f64) -> MediaInfo {
        MediaInfo {
            duration_s: dur,
            width: w,
            height: h,
            fps: 30.0,
            fps_num: 30,
            fps_den: 1,
            pix_fmt: "yuv420p".into(),
            vcodec: "h264".into(),
            acodec: Some("aac".into()),
            bit_rate: None,
            size_bytes: 0,
        }
    }

    fn sess() -> Session {
        Session::open(PathBuf::from("a.mp4"), info(1920, 1080, 10.0))
    }

    fn segs(s: &Session) -> Vec<(f64, f64)> {
        s.cur().segs.clone()
    }

    fn err<T>(r: Result<T, String>) -> String {
        r.err().unwrap_or_default()
    }

    #[test]
    fn open_starts_with_whole_clip() {
        let s = sess();
        assert_eq!(segs(&s), vec![(0.0, 10.0)]);
        assert_eq!((s.clip_count(), s.selected(), s.playhead()), (1, 0, 0.0));
        assert_eq!(s.segments_view(), vec![(0.0, 1.0)]);
        assert_eq!(s.kept_duration_s(), 10.0);
        assert_eq!((s.fps, s.smooth_fps, s.scale_height), (None, false, None));
        assert_eq!(s.subtitles_after_export, None);
    }

    #[test]
    fn split_at_playhead_makes_two_parts() {
        let mut s = sess();
        s.set_playhead(4.0);
        assert_eq!(s.split_at_playhead(), Ok(()));
        assert_eq!(segs(&s), vec![(0.0, 4.0), (4.0, 10.0)]);
        assert_eq!(s.segments_view(), vec![(0.0, 0.4), (0.4, 1.0)]);
        s.set_playhead(99.0);
        assert_eq!(s.playhead(), 10.0);
        s.set_playhead(-3.0);
        assert_eq!(s.playhead(), 0.0);
    }

    #[test]
    fn split_rejected_in_gap_and_near_edges() {
        let mut s = sess();
        for t in [0.0, 0.05, 9.95, 10.0] {
            s.set_playhead(t);
            assert_eq!(err(s.split_at_playhead()), "Nothing to split here", "t={t}");
        }
        s.set_playhead(5.0);
        assert_eq!(s.split_at_playhead(), Ok(()));
        // 5.0 is now a boundary: within 0.1 s of both neighbouring edges
        s.set_playhead(5.0);
        assert_eq!(err(s.split_at_playhead()), "Nothing to split here");
        assert_eq!(s.remove_segment(1), Ok(()));
        s.set_playhead(7.0);
        assert_eq!(err(s.split_at_playhead()), "Nothing to split here");
        assert_eq!(segs(&s), vec![(0.0, 5.0)]);
    }

    #[test]
    fn remove_middle_part_creates_gap() {
        let mut s = sess();
        for t in [3.0, 6.0] {
            s.set_playhead(t);
            assert_eq!(s.split_at_playhead(), Ok(()));
        }
        assert_eq!(s.remove_segment(1), Ok(()));
        assert_eq!(segs(&s), vec![(0.0, 3.0), (6.0, 10.0)]);
        assert!((s.kept_duration_s() - 7.0).abs() < 1e-9);
        assert_eq!(err(s.remove_segment(5)), "No such part");
    }

    #[test]
    fn cannot_remove_last_part() {
        let mut s = sess();
        assert_eq!(err(s.remove_segment(0)), "Keep at least one part");
        assert_eq!(segs(&s), vec![(0.0, 10.0)]);
    }

    #[test]
    fn trim_clamps_to_min_length_and_neighbours() {
        let mut s = sess();
        for t in [2.0, 4.0, 6.0] {
            s.set_playhead(t);
            assert_eq!(s.split_at_playhead(), Ok(()));
        }
        assert_eq!(s.remove_segment(1), Ok(())); // [(0,2),(4,6),(6,10)]
        s.trim_segment(1, true, 0.5); // cannot pass previous end (2.0)
        assert_eq!(segs(&s)[1], (2.0, 6.0));
        s.trim_segment(1, true, 9.0); // keeps 0.1 s
        assert!((segs(&s)[1].0 - 5.9).abs() < 1e-9);
        s.trim_segment(1, false, 99.0); // cannot pass next start (6.0)
        assert_eq!(segs(&s)[1].1, 6.0);
        s.trim_segment(1, false, 0.0);
        assert!((segs(&s)[1].1 - 6.0).abs() < 1e-9 && segs(&s)[1].1 - segs(&s)[1].0 >= 0.1 - 1e-9);
        s.trim_segment(2, false, 99.0); // last part: bounded by the clip
        assert_eq!(segs(&s)[2].1, 10.0);
        s.trim_segment(0, true, -5.0);
        assert_eq!(segs(&s)[0].0, 0.0);
        let before = segs(&s);
        s.trim_segment(9, true, 1.0); // out of range: no-op
        s.trim_segment(0, true, f64::NAN);
        assert_eq!(segs(&s), before);
    }

    #[test]
    fn undo_cuts_restores() {
        let mut s = sess();
        s.set_playhead(5.0);
        assert_eq!(s.split_at_playhead(), Ok(()));
        assert_eq!(s.remove_segment(0), Ok(()));
        s.undo_cuts();
        assert_eq!(segs(&s), vec![(0.0, 10.0)]);
    }

    #[test]
    fn move_and_remove_clips() {
        let mut s = sess();
        s.add_clip("b.mp4".into(), info(1280, 720, 4.0));
        s.add_clip("c.mp4".into(), info(1280, 720, 6.0));
        let names = |s: &Session| s.clips.iter().map(|c| c.path.to_string_lossy().into_owned()).collect::<Vec<_>>();
        s.select(1);
        s.set_playhead(3.5);
        s.move_clip(1, 99); // clamps to the end; selection follows
        assert_eq!((names(&s), s.selected()), (vec!["a.mp4".into(), "c.mp4".into(), "b.mp4".into()], 2));
        s.move_clip(0, 1); // an unselected clip moves across the selected one
        assert_eq!((names(&s)[0].as_str(), s.selected()), ("c.mp4", 2));
        s.move_clip(2, 0);
        assert_eq!((names(&s)[0].as_str(), s.selected()), ("b.mp4", 0));
        s.move_clip(7, 0); // out of range: no-op
        assert_eq!(names(&s)[0], "b.mp4");
        // remove: selection stays valid
        s.select(2);
        assert_eq!(s.remove_clip(0), Ok(()));
        assert_eq!(s.selected(), 1);
        assert_eq!(s.remove_clip(1), Ok(()));
        assert_eq!((s.selected(), s.clip_count()), (0, 1));
        assert_eq!(err(s.remove_clip(0)), "Keep at least one clip");
        s.select(5); // ignored
        assert_eq!(s.selected(), 0);
    }

    #[test]
    fn selecting_a_shorter_clip_clamps_the_playhead() {
        let mut s = sess();
        s.add_clip("b.mp4".into(), info(1280, 720, 4.0));
        s.set_playhead(8.0);
        s.select(1);
        assert_eq!(s.playhead(), 4.0);
    }

    #[test]
    fn to_project_whole_clip_has_no_segments() {
        let mut s = sess();
        s.add_clip("b.mp4".into(), info(1280, 720, 4.0));
        let p = s.to_project().unwrap_or_else(|e| panic!("{e}"));
        assert!(p.clips.iter().all(|c| c.segments.is_empty()));
        assert_eq!(p.output.subtitles, SubtitleMode::None);
        assert_eq!(p.output.scale, None);
    }

    #[test]
    fn to_project_cut_has_segments() {
        let mut s = sess();
        s.set_playhead(4.0);
        assert_eq!(s.split_at_playhead(), Ok(()));
        let p = s.to_project().unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(p.clips[0].segments, vec![(0.0, 4.0), (4.0, 10.0)]);
        // one trimmed part is a cut, not the whole clip
        assert_eq!(s.remove_segment(0), Ok(()));
        let p = s.to_project().unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(p.clips[0].segments, vec![(4.0, 10.0)]);
    }

    #[test]
    fn to_project_output_settings() {
        let mut s = sess();
        s.fps = Some(30);
        s.smooth_fps = true;
        s.scale_height = Some(720);
        s.codec = Codec::H264;
        s.subtitles_after_export = Some(SubtitleChoice::Burn);
        let p = s.to_project().unwrap_or_else(|e| panic!("{e}"));
        assert_eq!((p.output.fps, p.output.smooth_fps, p.output.scale), (Some(30), true, Some((1280, 720))));
        assert_eq!(p.output.codec, Codec::H264);
        assert_eq!(p.output.subtitles, SubtitleMode::None);
        s.fps = None; // smooth without a target would fail validate; it is dropped
        let p = s.to_project().unwrap_or_else(|e| panic!("{e}"));
        assert!(!p.output.smooth_fps);
    }

    #[test]
    fn total_duration_matches_project() {
        let mut s = sess();
        s.add_clip("b.mp4".into(), info(1280, 720, 4.0));
        s.set_playhead(2.0);
        assert_eq!(s.split_at_playhead(), Ok(()));
        assert_eq!(s.remove_segment(0), Ok(()));
        let p = s.to_project().unwrap_or_else(|e| panic!("{e}"));
        assert!((s.total_duration_s() - project::total_duration_s(&p)).abs() < 1e-9);
        assert!((s.total_duration_s() - 12.0).abs() < 1e-9);
    }

    #[test]
    fn scale_for_keeps_aspect_and_is_even() {
        assert_eq!(scale_for(720, 1920, 1080), (1280, 720));
        assert_eq!(scale_for(1080, 640, 480), (1440, 1080));
        assert_eq!(scale_for(721, 1921, 1081), (1280, 720));
        assert_eq!(scale_for(1, 1, 1000), (2, 2));
        assert_eq!(scale_for(720, 0, 0), (720, 720));
    }

    #[test]
    fn format_time_shapes() {
        assert_eq!(format_time(7.25), "0:07.2");
        assert_eq!(format_time(7.299), "0:07.2");
        assert_eq!(format_time(0.0), "0:00.0");
        assert_eq!(format_time(59.99), "0:59.9");
        assert_eq!(format_time(75.0), "1:15.0");
        assert_eq!(format_time(3723.0), "1:02:03.0");
        assert_eq!(format_time(-4.0), "0:00.0");
        assert_eq!(format_time(f64::NAN), "0:00.0");
    }

    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            self.0 >> 33
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
        fn time(&mut self) -> f64 {
            (self.next() % 40_000) as f64 / 1000.0 - 5.0 // -5..35, beyond any clip
        }
    }

    fn check(s: &Session, step: usize) {
        for (ci, c) in s.clips.iter().enumerate() {
            assert!(!c.segs.is_empty(), "step {step} clip {ci}: no parts");
            let mut prev_end = 0.0;
            for &(a, b) in &c.segs {
                assert!(a >= prev_end - 1e-9, "step {step} clip {ci}: unsorted/overlap {:?}", c.segs);
                assert!(b - a >= MIN_SEG - 1e-9 || c.segs.len() == 1, "step {step} clip {ci}: short {:?}", c.segs);
                assert!(a >= 0.0 && b <= c.info.duration_s + 1e-9, "step {step} clip {ci}: outside {:?}", c.segs);
                prev_end = b;
            }
        }
        assert!(s.selected() < s.clip_count(), "step {step}: selection out of range");
        assert!(s.playhead() >= 0.0 && s.playhead() <= s.duration(), "step {step}: playhead");
        assert!(s.to_project().is_ok(), "step {step}: {:?}", s.to_project().err());
        let p = s.to_project().unwrap_or_else(|e| panic!("{e}"));
        assert!((s.total_duration_s() - project::total_duration_s(&p)).abs() < 1e-9, "step {step}: total");
    }

    #[test]
    fn invariants_hold_for_random_edit_sequences() {
        let mut r = Lcg(0x5EED_1234);
        let mut s = sess();
        for step in 0..500 {
            let n = s.clip_count();
            let nseg = segs(&s).len();
            match r.below(9) {
                0 => {
                    let _ = s.split_at_playhead();
                }
                1 => {
                    let _ = s.remove_segment(r.below(nseg + 1));
                }
                2 => {
                    let t = r.time();
                    s.trim_segment(r.below(nseg + 1), r.below(2) == 0, t);
                }
                3 => s.undo_cuts(),
                4 => {
                    let t = r.time();
                    s.set_playhead(t);
                }
                5 => s.select(r.below(n + 1)),
                6 => {
                    if n < 6 {
                        let d = 1.0 + r.below(30) as f64 / 2.0;
                        s.add_clip(format!("c{step}.mp4").into(), info(1280, 720, d));
                    }
                }
                7 => {
                    let _ = s.remove_clip(r.below(n + 1));
                }
                _ => s.move_clip(r.below(n + 1), r.below(n + 1)),
            }
            check(&s, step);
        }
    }
}
