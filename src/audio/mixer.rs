use std::collections::VecDeque;

pub const TICK_SAMPLES: usize = 960;
const MAX_BUFFERED: usize = 48_000 * 2 * 2;

pub struct Mixer {
    sources: Vec<VecDeque<f32>>,
}

impl Mixer {
    pub fn new(sources: usize) -> Mixer {
        Mixer { sources: (0..sources).map(|_| VecDeque::new()).collect() }
    }

    pub fn push(&mut self, source: usize, samples: &[f32]) {
        let Some(buf) = self.sources.get_mut(source) else { return };
        buf.extend(samples);
        let excess = buf.len().saturating_sub(MAX_BUFFERED);
        buf.drain(..excess);
    }

    pub fn tick(&mut self) -> [f32; TICK_SAMPLES] {
        let mut out = [0.0f32; TICK_SAMPLES];
        for buf in &mut self.sources {
            let n = buf.len().min(TICK_SAMPLES);
            for (o, s) in out.iter_mut().zip(buf.drain(..n)) {
                *o += s;
            }
        }
        for o in &mut out {
            *o = o.clamp(-1.0, 1.0);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silent_source_still_produces_full_ticks() {
        let mut m = Mixer::new(2);
        for _ in 0..100 {
            assert_eq!(m.tick(), [0.0; TICK_SAMPLES]);
        }
    }

    #[test]
    fn sums_two_sources() {
        let mut m = Mixer::new(2);
        m.push(0, &[0.25; TICK_SAMPLES]);
        m.push(1, &[0.5; TICK_SAMPLES]);
        assert_eq!(m.tick(), [0.75; TICK_SAMPLES]);
    }

    #[test]
    fn clamps_overflow() {
        let mut m = Mixer::new(2);
        m.push(0, &[0.8; TICK_SAMPLES]);
        m.push(1, &[0.8; TICK_SAMPLES]);
        assert_eq!(m.tick(), [1.0; TICK_SAMPLES]);
    }

    #[test]
    fn partial_source_zero_fills_tail() {
        let mut m = Mixer::new(1);
        let head: Vec<f32> = (0..100).map(|i| i as f32 / 1000.0).collect();
        m.push(0, &head);
        let out = m.tick();
        assert_eq!(&out[..100], &head[..]);
        assert!(out[100..].iter().all(|&s| s == 0.0));
    }

    #[test]
    fn overflow_drops_oldest() {
        let mut m = Mixer::new(1);
        m.push(0, &[0.1; 192_000]);
        m.push(0, &[0.5; TICK_SAMPLES]);
        // 192_000 buffered = 200 ticks. Oldest 960 of the 0.1 run dropped,
        // so ticks 1..=199 drain the remaining 0.1s and tick 200 is the 0.5 run.
        for _ in 0..199 {
            assert_eq!(m.tick(), [0.1; TICK_SAMPLES]);
        }
        assert_eq!(m.tick(), [0.5; TICK_SAMPLES]);
        assert_eq!(m.tick(), [0.0; TICK_SAMPLES]);
    }

    #[test]
    fn push_to_unknown_source_is_ignored() {
        let mut m = Mixer::new(1);
        m.push(5, &[0.5; TICK_SAMPLES]);
        assert_eq!(m.tick(), [0.0; TICK_SAMPLES]);
    }
}
