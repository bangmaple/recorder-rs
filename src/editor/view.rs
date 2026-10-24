//! What the editor page shows, derived from a `Session`, and the small pure steps the page callbacks apply to it.

use super::session::{format_time, Session};

/// Everything the page reads from the session; the UI glue copies it into the Slint properties after every operation.
#[derive(Clone, Debug, PartialEq)]
pub struct EditorView {
    /// Kept parts of the selected clip as fractions (0..1) of its length.
    pub segments: Vec<(f32, f32)>,
    /// Playhead as a fraction (0..1) of the selected clip.
    pub playhead: f32,
    pub playhead_text: String,
    /// Kept length of the whole output (all clips).
    pub duration_text: String,
    /// File name and full length of every clip.
    pub clips: Vec<(String, String)>,
    pub selected: usize,
    /// The kept part the playhead is in (the one Remove part and the trim handles act on); `None` in a gap.
    pub playhead_seg: Option<usize>,
}

pub fn view(s: &Session) -> EditorView {
    let segs = s.segments_view();
    let d = s.selected_duration_s();
    let p = if d.is_finite() && d > 0.0 { s.playhead() / d } else { 0.0 };
    EditorView {
        segments: segs.iter().map(|&(a, b)| (a as f32, b as f32)).collect(),
        playhead: p as f32,
        playhead_text: format_time(s.playhead()),
        duration_text: format_time(s.total_duration_s()),
        clips: s.clip_list().into_iter().map(|(n, d)| (n, format_time(d))).collect(),
        selected: s.selected(),
        playhead_seg: part_at(&segs, p),
    }
}

/// The part containing `p`: the one that starts at or before it and ends after it (so on a cut, the part to its
/// right); failing that, one that ends exactly here (the end of a part before a gap, or of the clip).
fn part_at(segs: &[(f64, f64)], p: f64) -> Option<usize> {
    const EPS: f64 = 1e-9;
    segs.iter()
        .position(|&(a, b)| a <= p + EPS && p < b - EPS)
        .or_else(|| segs.iter().rposition(|&(a, b)| a <= p + EPS && p <= b + EPS))
}

/// Playhead to the point `f` (0..1) of the selected clip; clamped, non-finite ignored.
pub fn seek_fraction(s: &mut Session, f: f32) {
    s.set_playhead(f64::from(f) * s.selected_duration_s());
}

/// Playhead `delta_s` seconds from where it is (the arrow keys).
pub fn step_playhead(s: &mut Session, delta_s: f64) {
    s.set_playhead(s.playhead() + delta_s);
}

/// One edge of part `i` to the point `f` (0..1) of the selected clip (a trim-handle drag). The playhead follows the
/// edge: the handles belong to the part under the playhead, so they would vanish once the edge passed it.
pub fn trim_to_fraction(s: &mut Session, i: usize, start_handle: bool, f: f32) {
    let d = s.selected_duration_s();
    s.trim_segment(i, start_handle, f64::from(f) * d);
    if f.is_finite() {
        if let Some(&(a, b)) = s.segments_view().get(i) {
            s.set_playhead(if start_handle { a } else { b } * d);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::probe::MediaInfo;
    use crate::editor::session::Session;

    fn info(dur: f64) -> MediaInfo {
        MediaInfo {
            duration_s: dur,
            width: 1280,
            height: 720,
            fps: 30.0,
            fps_num: 30,
            fps_den: 1,
            pix_fmt: "yuv420p".into(),
            vcodec: "h264".into(),
            acodec: None,
            bit_rate: None,
            size_bytes: 0,
        }
    }

    fn sess() -> Session {
        Session::open("C:/v/a.mp4".into(), info(10.0)).unwrap_or_else(|e| panic!("{e}"))
    }

    #[test]
    fn fresh_session_view() {
        let v = view(&sess());
        assert_eq!(v.segments, vec![(0.0, 1.0)]);
        assert_eq!((v.playhead, v.playhead_text.as_str(), v.duration_text.as_str()), (0.0, "0:00.0", "0:10.0"));
        assert_eq!(v.clips, vec![("a.mp4".to_string(), "0:10.0".to_string())]);
        assert_eq!((v.selected, v.playhead_seg), (0, Some(0)));
    }

    #[test]
    fn split_and_remove_show_blocks_gap_and_shorter_duration() {
        let mut s = sess();
        for t in [3.0, 6.0] {
            s.set_playhead(t);
            assert_eq!(s.split_at_playhead(), Ok(()));
        }
        let v = view(&s);
        assert_eq!(v.segments.len(), 3);
        assert_eq!(s.remove_segment(1), Ok(()));
        let v = view(&s);
        assert_eq!(v.segments, vec![(0.0, 0.3), (0.6, 1.0)]);
        assert_eq!(v.duration_text, "0:07.0");
        assert_eq!(v.playhead_text, "0:06.0");
        assert_eq!(v.playhead_seg, Some(1), "playhead on the start edge of the part after the gap");
    }

    #[test]
    fn playhead_seg_is_none_in_a_gap_and_prefers_the_part_that_starts_here() {
        let mut s = sess();
        s.set_playhead(2.0);
        assert_eq!(s.split_at_playhead(), Ok(()));
        assert_eq!(view(&s).playhead_seg, Some(1), "on a cut: the part to the right");
        s.set_playhead(5.0);
        assert_eq!(s.split_at_playhead(), Ok(()));
        assert_eq!(s.remove_segment(1), Ok(())); // [(0,2),(5,10)]
        s.set_playhead(3.5);
        assert_eq!(view(&s).playhead_seg, None);
        s.set_playhead(2.0);
        assert_eq!(view(&s).playhead_seg, Some(0), "end of a part followed by a gap still belongs to it");
        s.set_playhead(10.0);
        assert_eq!(view(&s).playhead_seg, Some(1), "the very end belongs to the last part");
    }

    #[test]
    fn clips_and_selection() {
        let mut s = sess();
        assert_eq!(s.add_clip("D:/x/b.mkv".into(), info(75.0)), Ok(()));
        s.select(1);
        let v = view(&s);
        assert_eq!(v.clips, vec![("a.mp4".into(), "0:10.0".into()), ("b.mkv".into(), "1:15.0".into())]);
        assert_eq!(v.selected, 1);
        assert_eq!(v.duration_text, "1:25.0", "length of the whole output, not of the selected clip");
        seek_fraction(&mut s, 0.5);
        assert_eq!(view(&s).playhead_text, "0:37.5");
    }

    #[test]
    fn seek_fraction_maps_to_seconds_and_clamps() {
        let mut s = sess();
        seek_fraction(&mut s, 0.25);
        assert_eq!(s.playhead(), 2.5);
        seek_fraction(&mut s, 7.0);
        assert_eq!(s.playhead(), 10.0);
        seek_fraction(&mut s, -1.0);
        assert_eq!(s.playhead(), 0.0);
        seek_fraction(&mut s, 0.5);
        seek_fraction(&mut s, f32::NAN);
        assert_eq!(s.playhead(), 5.0, "NaN is ignored");
    }

    #[test]
    fn step_playhead_moves_by_seconds_and_clamps() {
        let mut s = sess();
        step_playhead(&mut s, 0.1);
        step_playhead(&mut s, 0.1);
        assert!((s.playhead() - 0.2).abs() < 1e-9);
        step_playhead(&mut s, -1.0);
        assert_eq!(s.playhead(), 0.0);
        step_playhead(&mut s, 99.0);
        assert_eq!(s.playhead(), 10.0);
        step_playhead(&mut s, f64::NAN);
        assert_eq!(s.playhead(), 10.0);
    }

    #[test]
    fn the_playhead_follows_a_dragged_edge_so_the_handles_stay_on_the_part() {
        // start handle dragged right in steps, playhead starting at 0
        let mut s = sess();
        for f in [0.1, 0.3, 0.6, 0.85] {
            trim_to_fraction(&mut s, 0, true, f);
            let v = view(&s);
            assert_eq!(v.segments[0].0, f, "the part keeps shrinking");
            assert_eq!(v.playhead_seg, Some(0), "handles stay on the part at {f}");
            assert!((v.playhead - f).abs() < 1e-6);
        }
        // end handle dragged left in steps, playhead starting at the end
        let mut s = sess();
        s.set_playhead(10.0);
        assert_eq!(view(&s).playhead_seg, Some(0));
        for f in [0.9, 0.6, 0.3] {
            trim_to_fraction(&mut s, 0, false, f);
            let v = view(&s);
            assert_eq!(v.segments[0].1, f);
            assert_eq!(v.playhead_seg, Some(0), "handles stay on the part at {f}");
        }
        // the clamp is followed too: the edge stops at the neighbour and so does the playhead
        let mut s = sess();
        s.set_playhead(4.0);
        assert_eq!(s.split_at_playhead(), Ok(()));
        trim_to_fraction(&mut s, 1, true, 0.1);
        assert_eq!(view(&s).playhead, 0.4);
        // a non-finite fraction moves nothing
        s.set_playhead(7.0);
        trim_to_fraction(&mut s, 1, true, f32::NAN);
        assert_eq!(s.playhead(), 7.0);
    }

    #[test]
    fn trim_to_fraction_moves_the_chosen_edge() {
        let mut s = sess();
        s.set_playhead(4.0);
        assert_eq!(s.split_at_playhead(), Ok(()));
        trim_to_fraction(&mut s, 0, false, 0.3);
        assert_eq!(view(&s).segments[0], (0.0, 0.3));
        trim_to_fraction(&mut s, 1, true, 0.35);
        assert_eq!(view(&s).segments[1].0, 0.35);
        trim_to_fraction(&mut s, 1, true, 0.1);
        assert_eq!(view(&s).segments[1].0, 0.3, "cannot cross the neighbour");
        let before = view(&s).segments;
        trim_to_fraction(&mut s, 9, true, 0.5);
        trim_to_fraction(&mut s, 0, true, f32::NAN);
        assert_eq!(view(&s).segments, before);
    }
}
