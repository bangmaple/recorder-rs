//! Edit session model: clips, kept segments, playhead and output drafts. Pure (no UI, no I/O); `to_project` hands the
//! result to the export engine.

use std::path::{Path, PathBuf};

use super::adjust::Adjustments;
use super::probe::MediaInfo;
use super::project::{self, Clip, EditProject, Output, SubtitleMode};
use super::subtitles::ModelChoice;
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
    /// A clip shorter than `MIN_SEG` (or without a duration) could not hold a valid part, so it cannot be edited.
    fn new(path: PathBuf, info: MediaInfo) -> Result<Self, String> {
        if !info.duration_s.is_finite() || info.duration_s <= 0.0 {
            return Err(crate::i18n::tr("Clip has no readable duration").into_owned());
        }
        if info.duration_s < MIN_SEG {
            return Err(crate::i18n::tr("Clip is too short to edit").into_owned());
        }
        let segs = vec![(0.0, info.duration_s)];
        Ok(ClipState { path, info, segs })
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
    /// No codec was picked for this file: see `Output::codec_auto`.
    pub codec_auto: bool,
    /// Opus instead of AAC (AV1 only).
    pub opus: bool,
    pub quality: Quality,
    pub subtitles_after_export: Option<SubtitleChoice>,
    /// Whisper language code: `auto` or one of `output_ui::LANGUAGES` (always accepted by `subtitles::transcribe`).
    pub sub_language: String,
    pub sub_model: ModelChoice,
}

impl Session {
    pub fn open(path: PathBuf, info: MediaInfo) -> Result<Session, String> {
        Ok(Session {
            clips: vec![ClipState::new(path, info)?],
            selected: 0,
            playhead: 0.0,
            adjust: Adjustments::default(),
            fps: None,
            smooth_fps: false,
            scale_height: None,
            codec: Codec::Hevc,
            codec_auto: true,
            opus: false,
            quality: Quality::Balanced,
            subtitles_after_export: None,
            sub_language: "auto".into(),
            sub_model: ModelChoice::TinyEn,
        })
    }

    /// Probe info of the first clip: the output's size and frame rate follow it.
    pub fn first_info(&self) -> &MediaInfo {
        &self.clips[0].info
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

    pub fn add_clip(&mut self, path: PathBuf, info: MediaInfo) -> Result<(), String> {
        self.clips.push(ClipState::new(path, info)?);
        Ok(())
    }

    pub fn remove_clip(&mut self, i: usize) -> Result<(), String> {
        if i >= self.clips.len() {
            return Err(crate::i18n::tr("No such clip").into_owned());
        }
        if self.clips.len() == 1 {
            return Err(crate::i18n::tr("Keep at least one clip").into_owned());
        }
        self.clips.remove(i);
        if i < self.selected {
            self.selected -= 1; // same clip, new index
        } else if i == self.selected {
            self.playhead = 0.0; // a different clip is selected now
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
        if i < self.clips.len() && i != self.selected {
            self.selected = i;
            self.playhead = 0.0;
        }
    }

    pub fn selected(&self) -> usize {
        self.selected
    }

    /// The source file of the selected clip.
    pub fn selected_path(&self) -> &Path {
        &self.cur().path
    }

    /// Full length of the selected clip (the scale the playhead and the part fractions are measured on).
    pub fn selected_duration_s(&self) -> f64 {
        self.duration()
    }

    /// File name and full length of every clip, in order.
    pub fn clip_list(&self) -> Vec<(String, f64)> {
        self.clips
            .iter()
            .map(|c| {
                let name = c.path.file_name().map_or_else(|| c.path.display().to_string(), |n| n.to_string_lossy().into_owned());
                (name, c.info.duration_s)
            })
            .collect()
    }

    /// Position of the clip made from `path`, if it is in the session.
    pub fn index_of(&self, path: &Path) -> Option<usize> {
        self.clips.iter().position(|c| c.path == path)
    }

    pub fn clip_count(&self) -> usize {
        self.clips.len()
    }

    pub fn set_playhead(&mut self, t: f64) {
        if !t.is_finite() {
            return;
        }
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
            return Err(crate::i18n::tr("Nothing to split here").into_owned());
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
            return Err(crate::i18n::tr("No such part").into_owned());
        }
        if segs.len() == 1 {
            return Err(crate::i18n::tr("Keep at least one part").into_owned());
        }
        segs.remove(i);
        Ok(())
    }

    /// Moves one edge of part `i` to `t`, clamped to keep the part at least `MIN_SEG`, clear of its neighbours and
    /// inside the clip. A non-finite `t` changes nothing.
    pub fn trim_segment(&mut self, i: usize, start_handle: bool, t: f64) {
        let dur = self.duration();
        let segs = &mut self.cur_mut().segs;
        let Some(&(s, e)) = segs.get(i) else {
            return;
        };
        if !t.is_finite() {
            return;
        }
        if start_handle {
            let lo = if i > 0 { segs[i - 1].1.max(0.0) } else { 0.0 };
            let hi = (e - MIN_SEG).min(dur);
            if lo <= hi {
                segs[i].0 = t.max(lo).min(hi);
            }
        } else {
            let hi = segs.get(i + 1).map_or(dur, |n| n.0.min(dur));
            let lo = (s + MIN_SEG).max(0.0);
            if lo <= hi {
                segs[i].1 = t.max(lo).min(hi);
            }
        }
    }

    pub fn undo_cuts(&mut self) {
        let d = self.duration();
        self.cur_mut().segs = vec![(0.0, d)];
        self.clamp_playhead();
    }

    /// Kept parts of the selected clip as fractions (0..1) of its duration (empty if it has none).
    pub fn segments_view(&self) -> Vec<(f64, f64)> {
        let d = self.duration();
        if !(d.is_finite() && d > 0.0) {
            return Vec::new();
        }
        self.cur().segs.iter().map(|&(s, e)| (s / d, e / d)).collect()
    }

    pub fn kept_duration_s(&self) -> f64 {
        self.cur().segs.iter().map(|(s, e)| e - s).sum()
    }

    pub fn total_duration_s(&self) -> f64 {
        self.clips.iter().map(|c| c.segs.iter().map(|(s, e)| e - s).sum::<f64>()).sum()
    }

    /// Whether the session holds work that opening another file would throw away: more than one clip, a clip cut or
    /// trimmed, adjustments, or an output draft that is not its default (the values `open` starts with).
    pub fn is_dirty(&self) -> bool {
        // Exhaustive on purpose (no `..`): a new `Session` field is a compile error here until it is classified as
        // "work worth keeping" (add it to the checks) or "view state" (bind it to `_`), and `is_dirty_matrix` covers it.
        let Session { clips, selected: _, playhead: _, adjust, fps, smooth_fps, scale_height, codec, codec_auto: _, opus, quality, subtitles_after_export, sub_language: _, sub_model: _ } = self;
        clips.len() > 1
            || clips.iter().any(|c| c.segs != [(0.0, c.info.duration_s)])
            || *adjust != Adjustments::default()
            || fps.is_some()
            || *smooth_fps
            || scale_height.is_some()
            || *codec != Codec::Hevc
            || *opus
            || *quality != Quality::Balanced
            || subtitles_after_export.is_some()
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
                codec_auto: self.codec_auto,
                opus: self.opus,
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
        Session::open(PathBuf::from("a.mp4"), info(1920, 1080, 10.0)).unwrap_or_else(|e| panic!("{e}"))
    }

    fn add(s: &mut Session, name: &str, dur: f64) {
        assert_eq!(s.add_clip(name.into(), info(1280, 720, dur)), Ok(()));
    }

    fn sel(s: &Session) -> String {
        s.cur().path.to_string_lossy().into_owned()
    }

    fn order(s: &Session) -> String {
        s.clips.iter().map(|c| c.path.to_string_lossy().into_owned()).collect::<Vec<_>>().join("")
    }

    /// a, b, c, d (names are the letters), `pick` selected.
    fn four(pick: usize) -> Session {
        let mut s = Session::open("a".into(), info(1280, 720, 10.0)).unwrap_or_else(|e| panic!("{e}"));
        for n in ["b", "c", "d"] {
            add(&mut s, n, 10.0);
        }
        s.select(pick);
        s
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
        assert_eq!((s.sub_language.as_str(), s.sub_model), ("auto", ModelChoice::TinyEn));
        assert_eq!((s.first_info().width, s.first_info().height), (1920, 1080));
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
        assert_eq!(segs(&s), before);
    }

    #[test]
    fn trim_handle_grows_a_minimum_size_part_back() {
        let near = |a: f64, b: f64| (a - b).abs() < 1e-9;
        // start handle, whole clip: squeeze to MIN_SEG, then drag back out to 2.0 and to the clip start
        let mut s = sess();
        s.trim_segment(0, true, 9.95);
        assert!(near(segs(&s)[0].0, 9.9) && near(segs(&s)[0].1, 10.0));
        s.trim_segment(0, true, 2.0);
        assert!(near(segs(&s)[0].0, 2.0));
        s.trim_segment(0, true, 9.95);
        s.trim_segment(0, true, -3.0);
        assert!(near(segs(&s)[0].0, 0.0));
        // end handle
        s.trim_segment(0, false, 0.05);
        assert!(near(segs(&s)[0].0, 0.0) && near(segs(&s)[0].1, 0.1));
        s.trim_segment(0, false, 7.0);
        assert!(near(segs(&s)[0].1, 7.0));
        s.trim_segment(0, false, 99.0);
        assert!(near(segs(&s)[0].1, 10.0));
    }

    #[test]
    fn trim_growing_back_stops_at_flush_and_gap_neighbours() {
        let near = |a: f64, b: f64| (a - b).abs() < 1e-9;
        let mut s = sess();
        for t in [2.0, 4.0, 6.0] {
            s.set_playhead(t);
            assert_eq!(s.split_at_playhead(), Ok(()));
        }
        assert_eq!(s.remove_segment(1), Ok(())); // [(0,2),(4,6),(6,10)]: part 1 has a gap before it and a flush neighbour after
        s.trim_segment(1, false, 4.0); // end handle squeezes it to MIN_SEG
        assert!(near(segs(&s)[1].0, 4.0) && near(segs(&s)[1].1, 4.1));
        s.trim_segment(1, true, 0.0); // gap neighbour: stops at its end (2.0)
        assert!(near(segs(&s)[1].0, 2.0));
        s.trim_segment(1, false, 99.0); // flush neighbour: stops at its start (6.0)
        assert!(near(segs(&s)[1].1, 6.0));
        s.trim_segment(0, false, 0.0); // part 0 to MIN_SEG, then its end handle may not enter the gap neighbour's part (starts at 2.0)
        s.trim_segment(0, false, 99.0);
        assert!(near(segs(&s)[0].1, 2.0));
        s.trim_segment(2, true, 9.95); // flush neighbour before part 2: start handle back to 0 stops at 6.0
        s.trim_segment(2, true, 0.0);
        assert!(near(segs(&s)[2].0, 6.0));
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
    fn is_dirty_matrix() {
        assert!(!sess().is_dirty(), "a fresh session has nothing to lose");
        // each edit that makes work worth keeping
        let cases: Vec<(&str, Box<dyn Fn(&mut Session)>)> = vec![
            ("split", Box::new(|s| {
                s.set_playhead(4.0);
                let _ = s.split_at_playhead();
            })),
            ("trim", Box::new(|s| s.trim_segment(0, true, 1.0))),
            ("second clip", Box::new(|s| add(s, "b.mp4", 3.0))),
            ("adjustment", Box::new(|s| s.adjust.brightness = 10)),
            ("fps", Box::new(|s| s.fps = Some(30))),
            ("smooth", Box::new(|s| s.smooth_fps = true)),
            ("scale", Box::new(|s| s.scale_height = Some(720))),
            ("codec", Box::new(|s| s.codec = Codec::H264)),
            ("quality", Box::new(|s| s.quality = Quality::High)),
            ("subtitles", Box::new(|s| s.subtitles_after_export = Some(SubtitleChoice::Embed))),
        ];
        for (name, change) in &cases {
            let mut s = sess();
            change(&mut s);
            assert!(s.is_dirty(), "{name} must make the session dirty");
        }
        // what leaves it clean
        let mut s = sess();
        // the transcript model and language are saved settings (Settings > General), not work in this session
        s.sub_language = "vi".into();
        s.sub_model = ModelChoice::BaseEn;
        assert!(!s.is_dirty(), "the transcript model and language are settings, not work");
        s.set_playhead(4.0);
        assert!(!s.is_dirty(), "moving the playhead is not work");
        let _ = s.split_at_playhead();
        assert!(s.is_dirty());
        s.undo_cuts();
        assert!(!s.is_dirty(), "undo cuts restores the clean state");
        s.trim_segment(0, false, 5.0);
        assert!(s.is_dirty());
        s.trim_segment(0, false, 10.0);
        assert!(!s.is_dirty(), "a trim put back to the whole clip");
        let mut s = four(2);
        assert!(s.is_dirty(), "several clips");
        assert_eq!(s.remove_clip(0), Ok(()));
        assert_eq!(s.remove_clip(0), Ok(()));
        assert_eq!(s.remove_clip(0), Ok(()));
        assert!(!s.is_dirty(), "back to one whole clip");
        s.select(0);
        assert!(!s.is_dirty());
    }

    #[test]
    fn open_and_add_reject_clips_too_short_or_unreadable() {
        for (d, msg) in [
            (0.05, "Clip is too short to edit"),
            (0.099, "Clip is too short to edit"),
            (0.0, "Clip has no readable duration"),
            (-1.0, "Clip has no readable duration"),
            (f64::NAN, "Clip has no readable duration"),
            (f64::INFINITY, "Clip has no readable duration"),
        ] {
            assert_eq!(err(Session::open("x".into(), info(10, 10, d))), msg, "open {d}");
            let mut s = sess();
            assert_eq!(err(s.add_clip("x".into(), info(10, 10, d))), msg, "add {d}");
            assert_eq!(s.clip_count(), 1);
        }
        assert!(Session::open("x".into(), info(10, 10, 0.1)).is_ok());
    }

    #[test]
    fn remove_clip_keeps_the_selected_clip_selected() {
        // (selected, removed) -> clip selected afterwards
        for (pick, i, want) in [
            (2, 0, "c"), // removed before the selection: same clip, lower index
            (2, 1, "c"),
            (2, 2, "d"), // the selected clip itself: the one that took its place
            (2, 3, "c"), // removed after the selection
            (3, 3, "c"), // selected last clip removed: the new last one
            (0, 0, "b"),
            (0, 2, "a"),
            (1, 0, "b"),
        ] {
            let mut s = four(pick);
            s.set_playhead(4.0);
            assert_eq!(s.remove_clip(i), Ok(()));
            assert_eq!(sel(&s), want, "selected {pick}, removed {i}");
            assert_eq!(s.clips[s.selected()].path.to_string_lossy(), want);
            // a different clip is selected now: playhead resets; the same clip keeps it
            assert_eq!(s.playhead(), if i == pick { 0.0 } else { 4.0 }, "selected {pick}, removed {i}");
        }
        let mut s = four(1);
        assert_eq!(err(s.remove_clip(9)), "No such clip");
        assert_eq!(order(&s), "abcd");
        let mut s = sess();
        assert_eq!(err(s.remove_clip(0)), "Keep at least one clip");
    }

    #[test]
    fn move_clip_keeps_the_selected_clip_selected() {
        // (selected, from, to) -> (order, clip selected afterwards)
        for (pick, from, to, ord, want) in [
            (1, 1, 3, "acdb", "b"),  // the selected clip moves forward
            (1, 1, 0, "bacd", "b"),  // ... backward
            (1, 1, 99, "acdb", "b"), // `to` clamps
            (1, 0, 3, "bcda", "b"),  // another clip jumps over the selection, forward
            (2, 3, 0, "dabc", "c"),  // ... backward
            (1, 0, 1, "bacd", "b"),  // lands exactly on the selected index
            (1, 3, 1, "adbc", "b"),
            (2, 0, 1, "bacd", "c"),  // does not reach the selection
            (1, 2, 3, "abdc", "b"),  // after the selection
            (3, 0, 0, "abcd", "d"),  // no move
            (2, 7, 0, "abcd", "c"),  // out of range: no-op
        ] {
            let mut s = four(pick);
            s.set_playhead(4.0);
            s.move_clip(from, to);
            assert_eq!(order(&s), ord, "selected {pick}, {from}->{to}");
            assert_eq!(sel(&s), want, "selected {pick}, {from}->{to}");
            assert_eq!(s.playhead(), 4.0, "moving never resets the playhead");
        }
    }

    #[test]
    fn selecting_another_clip_resets_the_playhead() {
        let mut s = four(0);
        s.set_playhead(4.0);
        s.select(0); // same clip
        assert_eq!(s.playhead(), 4.0);
        s.select(9); // invalid
        assert_eq!((s.selected(), s.playhead()), (0, 4.0));
        s.select(2);
        assert_eq!((sel(&s).as_str(), s.playhead()), ("c", 0.0));
        s.set_playhead(99.0); // still clamps to the selected clip
        assert_eq!(s.playhead(), 10.0);
    }

    #[test]
    fn non_finite_input_is_ignored() {
        let mut s = sess();
        s.set_playhead(3.0);
        for t in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            s.set_playhead(t);
            assert_eq!(s.playhead(), 3.0);
        }
        // a middle part with a non-trivial start, both handles
        for t in [3.0, 6.0] {
            s.set_playhead(t);
            assert_eq!(s.split_at_playhead(), Ok(()));
        }
        let before = segs(&s);
        assert_eq!(before[1], (3.0, 6.0));
        for t in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            s.trim_segment(1, true, t);
            s.trim_segment(1, false, t);
        }
        assert_eq!(segs(&s), before);
    }

    #[test]
    fn trimming_a_minimum_length_part_inward_changes_nothing() {
        let mut s = sess();
        s.cur_mut().segs = vec![(0.0, 4.0), (4.0, 4.1), (4.1, 10.0)];
        let before = segs(&s);
        for (h, t) in [(true, 4.05), (true, 9.0), (false, 4.0), (false, -1.0)] {
            s.trim_segment(1, h, t);
        }
        assert_eq!(segs(&s), before);
    }

    #[test]
    fn trim_never_leaves_the_clip_even_if_neighbours_say_otherwise() {
        let mut s = sess();
        s.cur_mut().segs = vec![(-2.0, -1.0), (1.0, 5.0), (20.0, 25.0)];
        s.trim_segment(1, true, -9.0);
        assert_eq!(segs(&s)[1].0, 0.0);
        s.trim_segment(1, false, 99.0);
        assert_eq!(segs(&s)[1].1, 10.0);
        // a neighbour that already overlaps the part leaves no room: nothing moves
        s.cur_mut().segs = vec![(0.0, 8.0), (6.0, 6.5), (7.0, 9.0)];
        let before = segs(&s);
        s.trim_segment(1, true, 5.0);
        assert_eq!(segs(&s), before);
    }

    #[test]
    fn segments_view_is_safe_without_a_duration() {
        let mut s = sess();
        s.cur_mut().info.duration_s = 0.0;
        assert!(s.segments_view().is_empty());
        s.cur_mut().info.duration_s = f64::NAN;
        assert!(s.segments_view().is_empty());
    }

    #[test]
    fn to_project_whole_clip_has_no_segments() {
        let mut s = sess();
        add(&mut s, "b.mp4", 4.0);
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
        add(&mut s, "b.mp4", 4.0);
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

    fn names(s: &Session) -> Vec<String> {
        s.clips.iter().map(|c| c.path.to_string_lossy().into_owned()).collect()
    }

    fn check(s: &Session, step: usize) {
        for (ci, c) in s.clips.iter().enumerate() {
            assert!(!c.segs.is_empty(), "step {step} clip {ci}: no parts");
            let mut prev_end = 0.0;
            for &(a, b) in &c.segs {
                assert!(a >= prev_end - 1e-9, "step {step} clip {ci}: unsorted/overlap {:?}", c.segs);
                assert!(b - a >= MIN_SEG - 1e-9, "step {step} clip {ci}: short {:?}", c.segs);
                assert!(a >= 0.0 && b <= c.info.duration_s + 1e-9, "step {step} clip {ci}: outside {:?}", c.segs);
                prev_end = b;
            }
        }
        assert!(s.selected() < s.clip_count(), "step {step}: selection out of range");
        assert!(s.playhead() >= 0.0 && s.playhead() <= s.duration(), "step {step}: playhead");
        let view = s.segments_view();
        let mut prev = 0.0;
        for &(f, t) in &view {
            assert!((0.0..=1.0 + 1e-9).contains(&f) && (0.0..=1.0 + 1e-9).contains(&t), "step {step}: view {view:?}");
            assert!(f < t && f >= prev - 1e-9, "step {step}: view {view:?}");
            prev = t;
        }
        let p = s.to_project().unwrap_or_else(|e| panic!("step {step}: {e}"));
        assert!((s.total_duration_s() - project::total_duration_s(&p)).abs() < 1e-9, "step {step}: total");
    }

    fn run_random(seed: u64) {
        let mut r = Lcg(seed);
        let mut s = sess();
        let mut next_id = 0;
        let durs = [0.15, 0.2, 0.25, 0.3, 0.5, 1.0, 3.0, 7.5, 15.0];
        for step in 0..500 {
            let n = s.clip_count();
            let nseg = segs(&s).len();
            let (id, pos, head, before) = (sel(&s), s.selected(), s.playhead(), names(&s));
            match r.below(13) {
                0..=2 => {
                    let _ = s.split_at_playhead();
                }
                3 => {
                    // a second split at the same playhead is always refused and changes nothing
                    let _ = s.split_at_playhead();
                    let after = segs(&s);
                    assert_eq!(err(s.split_at_playhead()), "Nothing to split here", "step {step}");
                    assert_eq!(segs(&s), after);
                }
                4 => {
                    let _ = s.remove_segment(r.below(nseg + 1));
                }
                5 => {
                    let (i, start) = (r.below(nseg + 1), r.below(2) == 0);
                    let t = if r.below(4) == 0 { f64::NAN } else { r.time() };
                    if r.below(3) == 0 {
                        // squeeze the part to MIN_SEG first, so the trim below starts from a minimum-size part
                        if let Some(&(a, b)) = segs(&s).get(i) {
                            s.trim_segment(i, start, if start { b } else { a });
                        }
                    }
                    let segs_before = segs(&s);
                    s.trim_segment(i, start, t);
                    if !t.is_finite() {
                        assert_eq!(segs(&s), segs_before, "step {step}: non-finite trim");
                    } else if let Some(&(a, b)) = segs_before.get(i) {
                        // a handle always reaches `t` when `t` is inside its allowed range, also for a MIN_SEG part
                        let (lo, hi, now) = if start {
                            (if i > 0 { segs_before[i - 1].1 } else { 0.0 }, b - MIN_SEG, segs(&s)[i].0)
                        } else {
                            (a + MIN_SEG, segs_before.get(i + 1).map_or(s.duration(), |n| n.0), segs(&s)[i].1)
                        };
                        if (lo..=hi).contains(&t) {
                            assert!((now - t).abs() < 1e-9, "step {step}: trim({i},{start},{t}) of {segs_before:?} gave {now}");
                        }
                    }
                }
                6 => s.undo_cuts(),
                7 => {
                    let t = r.time();
                    s.set_playhead(t);
                }
                8 => {
                    // an edge (or neighbour boundary) of a kept part, +- 0.05 / 0.1
                    let (a, b) = segs(&s)[r.below(nseg)];
                    let edge = if r.below(2) == 0 { a } else { b };
                    s.set_playhead(edge + [0.0, 0.05, -0.05, 0.1, -0.1][r.below(5)]);
                }
                9 => {
                    let i = r.below(n + 1);
                    s.select(i);
                    assert_eq!(names(&s), before);
                    if i >= n {
                        assert_eq!((sel(&s), s.playhead()), (id, head), "step {step}: invalid select");
                    } else {
                        assert_eq!(sel(&s), before[i], "step {step}: select({i})");
                        let want = if i == pos { head } else { 0.0 };
                        assert_eq!(s.playhead(), want, "step {step}: playhead on select({i}) from {pos}");
                    }
                }
                10 => {
                    if n < 6 {
                        let d = durs[r.below(durs.len())];
                        next_id += 1;
                        assert_eq!(s.add_clip(format!("c{next_id}").into(), info(1280, 720, d)), Ok(()));
                        assert_eq!((sel(&s), s.playhead()), (id, head), "step {step}: add keeps the selection");
                    }
                }
                11 => {
                    let i = r.below(n + 1);
                    if s.remove_clip(i).is_ok() {
                        let mut rest = before.clone();
                        rest.remove(i);
                        assert_eq!(names(&s), rest, "step {step}");
                        // documented rule: removing another clip keeps the selected clip; removing the selected one
                        // selects whichever took its index (the new last one if it was last), playhead 0.
                        let want = if i == pos { rest[pos.min(rest.len() - 1)].clone() } else { id.clone() };
                        assert_eq!(sel(&s), want, "step {step}: remove({i}) with selection {pos}");
                        assert_eq!(s.playhead(), if i == pos { 0.0 } else { head }, "step {step}");
                    } else {
                        assert!(i >= n || n == 1, "step {step}");
                        assert_eq!((sel(&s), s.playhead(), names(&s)), (id, head, before));
                    }
                }
                _ => {
                    let (from, to) = (r.below(n + 1), r.below(n + 1));
                    s.move_clip(from, to);
                    let mut want = before.clone();
                    if from < n {
                        let c = want.remove(from);
                        want.insert(to.min(n - 1), c);
                    }
                    assert_eq!(names(&s), want, "step {step}: move({from},{to})");
                    assert_eq!(sel(&s), id, "step {step}: move({from},{to}) must keep the selected clip");
                    assert_eq!(s.playhead(), head);
                }
            }
            check(&s, step);
        }
    }

    #[test]
    fn invariants_hold_for_random_edit_sequences() {
        for seed in [0x5EED_1234, 1, 0xDEAD_BEEF, 987_654_321, 0x0123_4567_89AB_CDEF] {
            run_random(seed);
        }
    }
}
