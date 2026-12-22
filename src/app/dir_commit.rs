//! The output folder commit rule of the General page (`ui/pages/general.slint`, which keeps its own markup): Enter and
//! focus loss save only when the text differs from what was last committed, and never while locked.

/// The folder text as last saved, or as pushed in while the field was not being edited.
#[derive(Default)]
pub struct DirCommit {
    committed: String,
}

impl DirCommit {
    /// Enter or focus loss. True = save now.
    pub fn commit(&mut self, current: &str, locked: bool) -> bool {
        if locked || current == self.committed {
            return false;
        }
        self.committed = current.to_string();
        true
    }

    /// A value pushed in from outside the field.
    pub fn external(&mut self, current: &str, focused: bool) {
        if !focused {
            self.committed = current.to_string();
        }
    }

    /// Typed while the lock began (F12 pressed, then the field was left): save it as soon as the lock ends.
    pub fn unlocked(&mut self, current: &str, focused: bool) -> bool {
        !focused && self.commit(current, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_commit_needs_a_difference_and_no_lock() {
        let mut d = DirCommit::default();
        d.external("D:/clips", false);
        assert!(!d.commit("D:/clips", false));
        assert!(!d.commit("D:/clipsz", true));
        assert!(!d.unlocked("D:/clipsz", true));
        assert!(d.unlocked("D:/clipsz", false));
        assert!(!d.commit("D:/clipsz", false));
    }
}
