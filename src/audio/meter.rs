//! Peak level of the audio being recorded, for the two meter bars. One `max(abs)` per block, no allocation.
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

/// Peak of each channel of interleaved stereo samples: non-finite counts as 0, result clamped to 0..=1.
pub fn peaks(interleaved_stereo: &[f32]) -> (f32, f32) {
    let (mut l, mut r) = (0f32, 0f32);
    for f in interleaved_stereo.as_chunks::<2>().0 {
        let (a, b) = (f[0].abs(), f[1].abs());
        if a.is_finite() { l = l.max(a) }
        if b.is_finite() { r = r.max(b) }
    }
    (l.min(1.0), r.min(1.0))
}

/// Max since the last `take`; f32 bits in atomics (non-negative floats order like their bits).
pub struct Meter(AtomicU32, AtomicU32);

impl Meter {
    pub const fn new() -> Self {
        Meter(AtomicU32::new(0), AtomicU32::new(0))
    }
    pub fn update(&self, l: f32, r: f32) {
        self.0.fetch_max(clean(l), Relaxed);
        self.1.fetch_max(clean(r), Relaxed);
    }
    pub fn take(&self) -> (f32, f32) {
        (f32::from_bits(self.0.swap(0, Relaxed)), f32::from_bits(self.1.swap(0, Relaxed)))
    }
}

impl Default for Meter {
    fn default() -> Self {
        Self::new()
    }
}

fn clean(v: f32) -> u32 {
    if v.is_finite() { v.clamp(0.0, 1.0).to_bits() } else { 0 }
}

pub static METER: Meter = Meter::new();

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peaks_math() {
        assert_eq!(peaks(&[f32::NAN, 0.1, -0.8, 0.2]), (0.8, 0.2));
        assert_eq!(peaks(&[f32::INFINITY, -3.0]), (0.0, 1.0));
        assert_eq!(peaks(&[]), (0.0, 0.0));
    }

    #[test]
    fn meter_take_resets() {
        let m = Meter::new();
        m.update(0.3, 0.1);
        m.update(0.2, 0.5);
        assert_eq!(m.take(), (0.3, 0.5));
        assert_eq!(m.take(), (0.0, 0.0));
    }
}
