//! The recording state mirrored into the tray, with a note on start and stop.

use crate::platform::linux::tray::{self as platform, TrayHandle};

/// Remembers the last state it mirrored.
#[derive(Default)]
pub struct Mirror {
    was: bool,
}

impl Mirror {
    /// Pushes the state to the tray; the notification (title, body) to send when a recording started or stopped.
    pub fn tick(&mut self, handle: &TrayHandle, recording: bool, secs: u64) -> Option<(String, String)> {
        handle.set_recording(recording, secs);
        platform::transition(std::mem::replace(&mut self.was, recording), recording).map(platform::note_text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::linux::tray::{self, MenuId, TrayBackend, TrayLive, TrayView};
    use std::sync::Arc;
    use std::time::Duration;

    struct Fake;
    struct Live;
    impl TrayLive for Live {
        fn update(&self, _: TrayView) {}
    }
    impl TrayBackend for Fake {
        fn spawn(&self, _: TrayView, _: Arc<dyn Fn(MenuId) + Send + Sync>) -> Result<Box<dyn TrayLive>, String> {
            Ok(Box::new(Live))
        }
    }

    #[test]
    fn a_note_only_on_the_two_transitions() {
        let handle = tray::start_with(Fake, Box::new(|_| {}), Duration::from_secs(5)).unwrap();
        let mut m = Mirror::default();
        let notes: Vec<_> = [false, true, true, false, false].into_iter().map(|r| m.tick(&handle, r, 3)).collect();
        let want = |n| Some(tray::note_text(n));
        assert_eq!(notes, [None, want(tray::Note::Started), None, want(tray::Note::Stopped), None]);
    }
}
