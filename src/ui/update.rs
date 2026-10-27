//! Updater glue: the General page card, the busy gate and the hand-off of the relaunch to `main`.

use std::cell::Cell;

/// Every start path (REC, F12, meeting, agent start, export, agent jobs) refuses with this while an update installs.
pub const UPDATING: &str = "An update is being installed; the app restarts in a moment";

thread_local! {
    /// Install was clicked and its worker has not reported yet (UI thread).
    static PENDING: Cell<bool> = const { Cell::new(false) };
}

/// UI thread: `Some(UPDATING)` while an update is installing or the app waits to restart.
pub fn start_blocked() -> Option<&'static str> {
    PENDING.with(Cell::get).then_some(UPDATING)
}

#[cfg(test)]
pub fn set_pending_for_test(on: bool) {
    PENDING.with(|p| p.set(on));
}
