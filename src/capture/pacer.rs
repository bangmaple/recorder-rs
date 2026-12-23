//! Constant-rate frame pacing for sources that deliver frames only when the screen changes (PipeWire is damage
//! driven). Pure: the caller owns the clock and passes `now`, so the whole behaviour is tested with a simulated one.
//! `Frame`/`PixFmt` mirror the PipeWire reader's types (L2.2) structurally; the controller reconciles the two.
use std::io::Write;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixFmt {
    Bgrx,
    Bgra,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub w: u32,
    pub h: u32,
    /// Bytes per row in `data` (may exceed `w * 4`).
    pub stride: usize,
    pub format: PixFmt,
    pub data: Vec<u8>,
}

impl Frame {
    /// Writes the picture as tightly packed rows (`w * 4` bytes each), what ffmpeg's `rawvideo` demuxer expects.
    pub fn write_tight(&self, out: &mut impl Write) -> std::io::Result<()> {
        let row = self.w as usize * 4;
        if self.stride == row {
            return out.write_all(&self.data[..(row * self.h as usize).min(self.data.len())]);
        }
        for r in self.data.chunks(self.stride.max(1)).take(self.h as usize) {
            out.write_all(&r[..row.min(r.len())])?;
        }
        Ok(())
    }
}

/// What a frame source says next (PipeWire, ScreenCaptureKit).
#[derive(Debug)]
pub enum FrameEvent {
    Frame(Frame),
    /// Sent for the first negotiated format and again whenever the size changes (window resized, monitor mode change).
    FormatChanged { w: u32, h: u32 },
    Ended,
    Timeout,
}

/// "Write the held frame once". Shared, so a duplicate costs a refcount, not a copy of the picture.
#[derive(Clone, Debug)]
pub struct Emit(pub Arc<Frame>);

pub struct Pacer {
    start: Instant,
    fps: u64,
    /// Index of the next tick; tick `k` is due at `start + k / fps`.
    next: u64,
    held: Option<Arc<Frame>>,
}

impl Pacer {
    pub fn new(fps: u32, start: Instant) -> Pacer {
        Pacer { start, fps: u64::from(fps.max(1)), next: 1, held: None }
    }

    /// A new picture arrived at `now`. Ticks that fell due before it are served with the previous picture first; the
    /// new one replaces the held one (a picture that no tick has seen yet is dropped).
    pub fn on_frame(&mut self, now: Instant, f: Frame) -> Vec<Emit> {
        let due = self.on_tick(now);
        self.held = Some(Arc::new(f));
        due
    }

    /// The clock reached `now`: one emit per due tick, all of the held picture (none before the first one arrived).
    pub fn on_tick(&mut self, now: Instant) -> Vec<Emit> {
        let mut out = Vec::new();
        while self.next_tick() <= now {
            out.extend(self.held.iter().map(|h| Emit(h.clone())));
            self.next += 1;
        }
        out
    }

    /// The newest picture.
    pub fn held(&self) -> Option<&Arc<Frame>> {
        self.held.as_ref()
    }

    /// When the next tick is due (the writer sleeps until then).
    pub fn next_tick(&self) -> Instant {
        self.start + Duration::from_nanos(self.next * 1_000_000_000 / self.fps)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(id: u8) -> Frame {
        Frame { w: 2, h: 1, stride: 8, format: PixFmt::Bgrx, data: vec![id; 8] }
    }

    fn id(e: &Emit) -> u8 {
        e.0.data[0]
    }

    fn ms(t0: Instant, n: u64) -> Instant {
        t0 + Duration::from_millis(n)
    }

    #[test]
    fn pacer_duplicates_last_frame_on_a_static_screen() {
        let t0 = Instant::now();
        let mut p = Pacer::new(30, t0);
        assert!(p.on_frame(t0, frame(7)).is_empty());
        let mut out = Vec::new();
        // the screen never changes again: one second of ticks, every 1/30 s
        for k in 1..=30u64 {
            out.extend(p.on_tick(t0 + Duration::from_nanos(k * 1_000_000_000 / 30)));
        }
        assert_eq!(out.len(), 30);
        assert!(out.iter().all(|e| id(e) == 7));
    }

    #[test]
    fn pacer_emits_nothing_before_the_first_frame() {
        let t0 = Instant::now();
        let mut p = Pacer::new(30, t0);
        assert!(p.on_tick(ms(t0, 500)).is_empty());
        // ticks that passed with nothing to show are not made up later
        assert!(p.on_frame(ms(t0, 510), frame(1)).is_empty());
        assert_eq!(p.on_tick(ms(t0, 540)).len(), 1);
    }

    #[test]
    fn pacer_drops_extra_frames_within_a_tick() {
        let t0 = Instant::now();
        let mut p = Pacer::new(30, t0); // tick every 33.3 ms
        let mut out = Vec::new();
        out.extend(p.on_frame(ms(t0, 5), frame(1)));
        out.extend(p.on_frame(ms(t0, 10), frame(2)));
        out.extend(p.on_frame(ms(t0, 20), frame(3)));
        out.extend(p.on_tick(ms(t0, 34)));
        assert_eq!(out.len(), 1, "three frames inside one tick give one output");
        assert_eq!(id(&out[0]), 3, "the newest one wins");
    }

    #[test]
    fn pacer_serves_due_ticks_with_the_old_frame_before_a_late_new_one() {
        let t0 = Instant::now();
        let mut p = Pacer::new(10, t0); // tick every 100 ms
        p.on_frame(ms(t0, 1), frame(1));
        // nothing happened for 350 ms, then a new picture: ticks 1..=3 are still the old picture
        let out = p.on_frame(ms(t0, 350), frame(2));
        assert_eq!(out.iter().map(id).collect::<Vec<_>>(), vec![1, 1, 1]);
        let out = p.on_tick(ms(t0, 400));
        assert_eq!(out.iter().map(id).collect::<Vec<_>>(), vec![2]);
    }

    #[test]
    fn pacer_fills_a_stalled_clock_with_duplicates() {
        let t0 = Instant::now();
        let mut p = Pacer::new(10, t0);
        p.on_frame(ms(t0, 1), frame(9));
        assert_eq!(p.on_tick(ms(t0, 1000)).len(), 10);
        assert_eq!(p.on_tick(ms(t0, 1000)).len(), 0, "a tick is served once");
    }

    #[test]
    fn pacer_is_constant_rate_over_5_seconds() {
        for fps in [24u32, 30, 60] {
            let t0 = Instant::now();
            let mut p = Pacer::new(fps, t0);
            let (mut seed, mut next_frame, mut n, mut out) = (12345u64, 0u64, 0u8, Vec::new());
            // simulated clock, 1 ms steps; frames arrive at irregular 3..120 ms gaps (bursty, then a static stretch)
            for t in 0..=5000u64 {
                let now = ms(t0, t);
                if t >= next_frame {
                    seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                    next_frame = t + 3 + (seed >> 33) % 118;
                    n = n.wrapping_add(1);
                    out.extend(p.on_frame(now, frame(n)));
                }
                out.extend(p.on_tick(now));
            }
            let want = 5 * fps as usize;
            assert!(out.len().abs_diff(want) <= 1, "{fps} fps: {} emits, want {want}", out.len());
            // never reorders: the picture number only goes forward (mod 256 wrap excluded by the 5 s / >=3 ms gap bound)
            let ids: Vec<u8> = out.iter().map(id).collect();
            assert!(ids.windows(2).all(|w| w[0] <= w[1] || w[0] > 200), "{ids:?}");
        }
    }

    #[test]
    fn next_tick_is_the_following_grid_point() {
        let t0 = Instant::now();
        let mut p = Pacer::new(60, t0);
        assert_eq!(p.next_tick(), t0 + Duration::from_nanos(16_666_666));
        p.on_tick(ms(t0, 20));
        assert_eq!(p.next_tick(), t0 + Duration::from_nanos(2 * 1_000_000_000 / 60));
    }

    #[test]
    fn write_tight_removes_row_padding() {
        let f = Frame { w: 2, h: 2, stride: 12, format: PixFmt::Bgra, data: (0..24).collect() };
        let mut v = Vec::new();
        f.write_tight(&mut v).unwrap();
        assert_eq!(v, [0, 1, 2, 3, 4, 5, 6, 7, 12, 13, 14, 15, 16, 17, 18, 19]);
        let tight = Frame { w: 2, h: 1, stride: 8, format: PixFmt::Bgra, data: vec![5; 8] };
        let mut v = Vec::new();
        tight.write_tight(&mut v).unwrap();
        assert_eq!(v, vec![5; 8]);
    }
}
