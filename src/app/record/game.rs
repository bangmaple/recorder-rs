//! The game recording of a session: what it captures, what it asks of the machine and when it continues in a new file.

use crate::games::record::{on_capture_ended, Ended};
use crate::games::run::{any_alive, live_window, GameWin, Stamp, WinRunSources};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

/// A game recording continues into at most this many files (a window that dies at once cannot loop forever).
pub const MAX_PARTS: u32 = 20;
/// A part shorter than this did not end because the game changed its window (a failing capture would loop).
pub const MIN_PART: Duration = Duration::from_secs(3);

/// The game being recorded (one file per `part`).
#[derive(Clone, Debug, PartialEq)]
pub struct GameStart {
    pub key: String,
    pub title: String,
    /// Process that owns the window being captured; its tree supplies the audio. Set again for every part.
    pub pid: u32,
    /// The game's processes when it was matched, each with its creation time.
    pub pids: Vec<Stamp>,
    pub hwnd: isize,
    pub part: u32,
}

impl GameStart {
    /// The window owner with its creation time.
    fn stamp(&self) -> Option<Stamp> {
        self.pids.iter().copied().find(|s| s.0 == self.pid)
    }
}

/// Everything a game start and a capture end ask of the machine; tests replace it.
#[derive(Clone)]
#[allow(clippy::type_complexity, reason = "boxed or Arc callback types, used once each")]
pub struct GameHooks {
    /// The window to capture among these processes (those that still run as themselves). Walks the process list and
    /// the windows: worker thread only.
    pub window_finder: Arc<dyn Fn(&[Stamp]) -> Option<GameWin> + Send + Sync>,
    /// Whether any of these processes still runs as itself. Worker thread only.
    pub alive: Arc<dyn Fn(&[Stamp]) -> bool + Send + Sync>,
    pub fullscreen: Arc<dyn Fn(&[u32]) -> bool + Send + Sync>,
    pub window_facts: Arc<dyn Fn(isize) -> Option<(i32, i32, u32)> + Send + Sync>,
    pub gfxcapture: Arc<dyn Fn() -> bool + Send + Sync>,
    /// Process id of the foreground window (Game mode picks the game in front).
    pub foreground_pid: Arc<dyn Fn() -> Option<u32> + Send + Sync>,
    /// A part that ended sooner than this is a failure, not a window change: no continuation.
    pub min_part: Duration,
}

#[cfg(windows)]
use crate::engine::ffmpeg::gfxcapture_available;

/// Window capture (`gfxcapture`) is a Windows-only ffmpeg filter.
#[cfg(not(windows))]
fn gfxcapture_available() -> bool {
    false
}

impl Default for GameHooks {
    fn default() -> Self {
        GameHooks {
            window_finder: Arc::new(|s| live_window(&WinRunSources, s)),
            alive: Arc::new(|s| any_alive(&WinRunSources, s)),
            fullscreen: Arc::new(crate::games::record::fullscreen_now),
            window_facts: Arc::new(crate::games::record::window_facts),
            gfxcapture: Arc::new(gfxcapture_available),
            foreground_pid: Arc::new(crate::games::record::foreground_pid),
            min_part: MIN_PART,
        }
    }
}

/// A game output that holds nothing is removed (a capture that never produced a frame leaves a 0-byte file).
pub fn drop_empty(path: Option<&Path>) {
    if let Some(p) = path.filter(|p| std::fs::metadata(p).is_ok_and(|m| m.len() == 0)) {
        let _ = std::fs::remove_file(p);
    }
}

/// The game file to continue into after its capture ended by itself, None when the recording is over. It goes on only
/// when the part ran at least `min_part` (a failing capture would loop), the process that owns the captured window
/// still runs as itself (a surviving launcher or helper does not count) and now shows another window. Worker thread.
pub fn next_game_part(h: &GameHooks, g: GameStart, ran: Duration) -> Option<GameStart> {
    if g.part >= MAX_PARTS || ran < h.min_part {
        return None;
    }
    let me = g.stamp()?;
    let alive = (h.alive)(&[me]);
    let window = if alive { (h.window_finder)(&[me]).filter(|w| w.pid == g.pid && w.hwnd != g.hwnd) } else { None };
    match (on_capture_ended(alive, window.map(|w| w.hwnd)), window) {
        (Ended::Continue(hwnd), Some(w)) => Some(GameStart { hwnd, pid: w.pid, part: g.part + 1, ..g }),
        _ => None,
    }
}
