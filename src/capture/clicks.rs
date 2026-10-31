//! Mouse click polling for the click effects overlay (T3). Polling only: no hooks (spec 7).

/// The mouse as the overlay thread reads it; tests use a fake.
pub trait MouseSource {
    /// (left, right) physical buttons held down.
    fn physical(&self) -> (bool, bool);
    /// Cursor position in physical screen px.
    fn pos(&self) -> (i32, i32);
    /// Primary and secondary buttons swapped (left-handed setting).
    fn swapped(&self) -> bool;
}

/// A logical button press at the cursor position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Click {
    Left(i32, i32),
    Right(i32, i32),
}

/// Turns polled button states into press events (down edges only).
#[derive(Default)]
pub struct EdgeDetector {
    down: (bool, bool),
}

impl EdgeDetector {
    pub fn feed(&mut self, m: &dyn MouseSource) -> Vec<Click> {
        let (l, r) = m.physical();
        // the physical left button is the logical right one when the buttons are swapped
        let now = if m.swapped() { (r, l) } else { (l, r) };
        let (x, y) = m.pos();
        let mut out = Vec::new();
        if now.0 && !self.down.0 {
            out.push(Click::Left(x, y));
        }
        if now.1 && !self.down.1 {
            out.push(Click::Right(x, y));
        }
        self.down = now;
        out
    }
}

pub const RIPPLE_MS: u32 = 400;
pub const RIPPLE_PX: f32 = 56.0;
pub const HALO_PX: u32 = 48;
pub const HALO_ALPHA: f32 = 0.35;

/// (radius px, alpha) of a ripple `t_ms` after its click; None once it has faded.
pub fn ripple_at(t_ms: u32) -> Option<(f32, f32)> {
    (t_ms < RIPPLE_MS).then(|| {
        let f = t_ms as f32 / RIPPLE_MS as f32;
        (RIPPLE_PX * f, 1.0 - f)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    struct Fake {
        b: Cell<(bool, bool)>,
        swap: bool,
    }
    impl MouseSource for Fake {
        fn physical(&self) -> (bool, bool) {
            self.b.get()
        }
        fn pos(&self) -> (i32, i32) {
            (5, -7)
        }
        fn swapped(&self) -> bool {
            self.swap
        }
    }

    fn run(swap: bool, seq: &[(bool, bool)]) -> Vec<Click> {
        let m = Fake { b: Cell::new((false, false)), swap };
        let mut d = EdgeDetector::default();
        seq.iter().flat_map(|s| {
            m.b.set(*s);
            d.feed(&m)
        }).collect()
    }

    #[test]
    fn edge_detector_left_right_down_up() {
        let seq = [(false, false), (true, false), (false, false), (false, true), (false, false), (true, true)];
        assert_eq!(run(false, &seq), vec![Click::Left(5, -7), Click::Right(5, -7), Click::Left(5, -7), Click::Right(5, -7)]);
    }

    #[test]
    fn swapped_buttons_map_physical_to_logical() {
        assert_eq!(run(true, &[(true, false)]), vec![Click::Right(5, -7)]);
        assert_eq!(run(true, &[(false, true)]), vec![Click::Left(5, -7)]);
    }

    #[test]
    fn held_button_emits_once() {
        assert_eq!(run(false, &[(true, false); 10]), vec![Click::Left(5, -7)]);
    }

    #[test]
    fn ripple_frames() {
        assert_eq!(ripple_at(0), Some((0.0, 1.0)));
        assert_eq!(ripple_at(200), Some((28.0, 0.5)));
        assert_eq!(ripple_at(400), None);
        assert_eq!(ripple_at(10_000), None);
    }
}
