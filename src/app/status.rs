//! Which status text is current, so a late async result cannot overwrite a newer one.
use std::cell::Cell;

/// Bumped by every status change (UI thread), so a late async result can tell its request is stale.
#[derive(Default)]
pub struct StatusGen(Cell<u64>);

impl StatusGen {
    pub const fn new() -> Self {
        Self(Cell::new(0))
    }

    pub fn bump(&self) {
        self.0.set(self.0.get() + 1);
    }

    pub fn now(&self) -> u64 {
        self.0.get()
    }

    /// Runs `f` (a late async result, e.g. a shell error) only if no status was set since `since` was read.
    pub fn apply_if_unchanged(&self, since: u64, f: impl FnOnce()) {
        if self.now() == since {
            f();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_status_change_invalidates_earlier_requests() {
        let gen = StatusGen::default();
        let at_request = gen.now();
        let mut applied = 0;
        gen.apply_if_unchanged(at_request, || applied += 1);
        assert_eq!(applied, 1, "status untouched: the late error is shown");
        gen.bump(); // what set_status does
        gen.apply_if_unchanged(at_request, || applied += 1);
        assert_eq!(applied, 1, "a newer status must not be overwritten");
        gen.apply_if_unchanged(gen.now(), || applied += 1);
        assert_eq!(applied, 2);
    }
}
