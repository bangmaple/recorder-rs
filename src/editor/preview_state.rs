//! Pure bookkeeping of the editor preview (no UI, no ffmpeg): which worker result is still wanted, when a burst of
//! changes has settled, which frame is being asked for, the note under the preview, and a small cache of decoded frames.
//! `src/ui/preview.rs` applies the answers.

use super::adjust::{filter_chain, Adjustments};
use super::preview::FrameCache;
use super::session::Session;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Shown under the preview while the noise slider is used: the preview filter leaves noise reduction out.
pub const NOISE_NOTE: &str = "Noise reduction is not shown accurately in the preview. Export a short section to judge it.";

/// Generation counters, one per kind of worker result. A result is accepted only if its generation is the latest one
/// begun for its kind; everything older is stale and must be dropped.
#[derive(Clone, Debug, Default)]
pub struct PreviewGen {
    load: u64,
    render: u64,
}

impl PreviewGen {
    /// A new frame is being loaded. Renders of the old frame are stale from now on.
    pub fn begin_load(&mut self) -> u64 {
        self.load += 1;
        self.render += 1;
        self.load
    }

    pub fn begin_render(&mut self) -> u64 {
        self.render += 1;
        self.render
    }

    pub fn accept_load(&self, g: u64) -> bool {
        g == self.load
    }

    pub fn accept_render(&self, g: u64) -> bool {
        g == self.render
    }
}

/// Settles a burst of changes: `touch` on every change, `due` once the last one is `delay` old. The clock is passed in.
#[derive(Clone, Debug, Default)]
pub struct Debouncer {
    last: Option<Instant>,
}

impl Debouncer {
    pub fn touch(&mut self, now: Instant) {
        self.last = Some(now);
    }

    pub fn due(&self, now: Instant, delay: Duration) -> bool {
        self.last.is_some_and(|t| now.saturating_duration_since(t) >= delay)
    }

    /// Something was touched and has not been taken yet.
    pub fn pending(&self) -> bool {
        self.last.is_some()
    }

    pub fn reset(&mut self) {
        self.last = None;
    }
}

/// Which frame the preview shows: a source file and a time rounded to 100 ms.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameKey {
    pub path: PathBuf,
    pub time_ms: u64,
}

/// The key of the frame at `t_s` seconds of `path` (negative or non-finite times are 0).
pub fn key(path: &Path, t_s: f64) -> FrameKey {
    let t = if t_s.is_finite() { t_s.max(0.0) } else { 0.0 };
    FrameKey { path: path.to_path_buf(), time_ms: (t * 10.0).round() as u64 * 100 }
}

/// The key for the session's playhead: the end of a clip has no decodable frame, so it is held back by 0.1 s.
pub fn frame_key(s: &Session) -> FrameKey {
    key(s.selected_path(), s.playhead().min(s.selected_duration_s() - 0.1))
}

/// Whether showing `new` needs a new frame decoded (anything but the very key already asked for).
pub fn need_reload(old: Option<&FrameKey>, new: &FrameKey) -> bool {
    old != Some(new)
}

/// The note under the preview for these adjustments.
pub fn note_for(adj: &Adjustments) -> Option<&'static str> {
    (adj.noise_reduction > 0).then_some(NOISE_NOTE)
}

/// What the preview shows for a frame once it is there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shown {
    /// The decoded frame as it is: compare is held, or the adjustments change nothing (no ffmpeg run).
    Original,
    /// The frame run through the adjustments.
    Adjusted,
}

pub fn shown(adj: &Adjustments, compare: bool) -> Shown {
    if compare || filter_chain(adj, 960, true).is_none() {
        Shown::Original
    } else {
        Shown::Adjusted
    }
}

/// The last few decoded frames, least recently used out first.
#[derive(Debug, Default)]
pub struct FrameCacheSet {
    entries: Vec<(FrameKey, Arc<FrameCache>)>,
}

impl FrameCacheSet {
    pub const CAPACITY: usize = 4;

    pub fn get(&mut self, k: &FrameKey) -> Option<Arc<FrameCache>> {
        let i = self.entries.iter().position(|(e, _)| e == k)?;
        let hit = self.entries.remove(i);
        let frame = hit.1.clone();
        self.entries.push(hit);
        Some(frame)
    }

    pub fn insert(&mut self, k: FrameKey, frame: Arc<FrameCache>) {
        self.entries.retain(|(e, _)| e != &k);
        self.entries.push((k, frame));
        if self.entries.len() > Self::CAPACITY {
            self.entries.remove(0);
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    fn frame(t: f64) -> Arc<FrameCache> {
        Arc::new(FrameCache { png: vec![1], width: 960, source: p("a.mp4"), time_s: t })
    }

    #[test]
    fn stale_results_are_dropped_per_kind() {
        let mut g = PreviewGen::default();
        let (l1, l2) = (g.begin_load(), g.begin_load());
        assert!(!g.accept_load(l1), "an older load after a newer began");
        assert!(g.accept_load(l2));
        let (r1, r2) = (g.begin_render(), g.begin_render());
        assert!(!g.accept_render(r1));
        assert!(g.accept_render(r2));
        // the kinds do not invalidate each other the wrong way round: a render does not stale the load
        assert!(g.accept_load(l2));
    }

    #[test]
    fn a_new_frame_load_invalidates_older_renders() {
        let mut g = PreviewGen::default();
        let _l = g.begin_load();
        let r = g.begin_render(); // render of that frame, in flight
        assert!(g.accept_render(r));
        let l2 = g.begin_load(); // the playhead moved on
        assert!(!g.accept_render(r), "a render of the old frame must not show over the new one");
        let r2 = g.begin_render();
        assert!(g.accept_render(r2) && g.accept_load(l2));
    }

    #[test]
    fn debouncer_coalesces_bursts() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let delay = Duration::from_millis(100);
        let mut d = Debouncer::default();
        assert!(!d.due(at(1000), delay), "nothing touched, nothing due");
        assert!(!d.pending());
        d.touch(at(0));
        assert!(d.pending());
        assert!(!d.due(at(99), delay));
        d.touch(at(90)); // a burst keeps pushing it back
        assert!(!d.due(at(189), delay));
        assert!(d.due(at(190), delay));
        d.reset();
        assert!(!d.due(at(5000), delay) && !d.pending());
        // a clock that went backwards is not "due"
        d.touch(at(500));
        assert!(!d.due(at(400), delay));
    }

    #[test]
    fn keys_round_to_100_ms() {
        let a = p("a.mp4");
        assert_eq!(key(&a, 1.0).time_ms, 1000);
        assert_eq!(key(&a, 1.04).time_ms, 1000);
        assert_eq!(key(&a, 1.05).time_ms, 1100);
        assert_eq!(key(&a, 1.049_999).time_ms, 1000);
        assert_eq!(key(&a, -3.0).time_ms, 0);
        assert_eq!(key(&a, f64::NAN).time_ms, 0);
        assert_eq!(key(&a, 61.26).time_ms, 61300);
    }

    #[test]
    fn the_session_playhead_maps_to_a_key_and_the_clip_end_is_held_back() {
        use crate::editor::probe::MediaInfo;
        let info = MediaInfo {
            duration_s: 10.0,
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
        };
        let mut s = Session::open(p("D:/v/a.mp4"), info).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(frame_key(&s), FrameKey { path: p("D:/v/a.mp4"), time_ms: 0 });
        s.set_playhead(4.26);
        assert_eq!(frame_key(&s).time_ms, 4300);
        s.set_playhead(10.0);
        assert_eq!(frame_key(&s).time_ms, 9900, "no frame can be decoded at the very end");
    }

    #[test]
    fn need_reload_only_when_the_key_differs() {
        let (a, b) = (key(&p("a.mp4"), 1.0), key(&p("b.mp4"), 1.0));
        assert!(need_reload(None, &a));
        assert!(!need_reload(Some(&a), &key(&p("a.mp4"), 1.03)), "within the same 100 ms");
        assert!(need_reload(Some(&a), &key(&p("a.mp4"), 1.1)));
        assert!(need_reload(Some(&a), &b), "another file at the same time");
    }

    #[test]
    fn noise_note_only_when_noise_reduction_is_used() {
        let mut adj = Adjustments::default();
        assert_eq!(note_for(&adj), None);
        adj.brightness = 40;
        assert_eq!(note_for(&adj), None);
        adj.noise_reduction = 1;
        assert_eq!(note_for(&adj), Some("Noise reduction is not shown accurately in the preview. Export a short section to judge it."));
        adj.noise_reduction = 0;
        assert_eq!(note_for(&adj), None);
    }

    #[test]
    fn shown_is_original_when_neutral_or_comparing() {
        let neutral = Adjustments::default();
        let bright = Adjustments { brightness: 40, ..Adjustments::default() };
        assert_eq!(shown(&neutral, false), Shown::Original);
        assert_eq!(shown(&bright, false), Shown::Adjusted);
        assert_eq!(shown(&bright, true), Shown::Original);
        // noise is previewed with a cheaper filter (hence the note), so it still needs a render
        assert_eq!(shown(&Adjustments { noise_reduction: 50, ..Adjustments::default() }, false), Shown::Adjusted);
    }

    #[test]
    fn frame_cache_keeps_the_last_four_used() {
        let mut c = FrameCacheSet::default();
        assert!(c.is_empty());
        let k = |s: u32| key(&p("a.mp4"), f64::from(s));
        for s in 1..=4 {
            c.insert(k(s), frame(f64::from(s)));
        }
        assert_eq!(c.len(), 4);
        assert!(c.get(&k(1)).is_some(), "1 is now the most recently used");
        c.insert(k(5), frame(5.0)); // evicts 2, the least recently used
        assert_eq!(c.len(), 4);
        assert!(c.get(&k(2)).is_none());
        for s in [1, 3, 4, 5] {
            assert!(c.get(&k(s)).is_some_and(|f| (f.time_s - f64::from(s)).abs() < 1e-9), "{s} lost");
        }
        // inserting a key again replaces it instead of duplicating
        c.insert(k(5), frame(50.0));
        assert_eq!(c.len(), 4);
        assert!(c.get(&k(5)).is_some_and(|f| (f.time_s - 50.0).abs() < 1e-9));
    }
}
