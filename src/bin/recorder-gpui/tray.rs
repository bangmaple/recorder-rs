//! The status-notifier tray: its menu, and the recording state mirrored into it (Linux only).

use std::time::Duration;

use gpui::{App, Entity};
use recorder::app::{hotkey::from_portal, tray::Mirror};
use recorder::platform::linux::tray::{self, TrayAction};

use crate::{host::Msg, lifecycle, shortcuts, state::AppState};

/// What a menu entry does.
pub fn apply(state: &Entity<AppState>, action: TrayAction, cx: &mut App) {
    match action {
        TrayAction::Hot(a) => shortcuts::run_action(state, from_portal(a), cx),
        TrayAction::ShowWindow => lifecycle::show(state, cx),
        TrayAction::Quit => lifecycle::request_quit(state, cx),
    }
}

/// Starts the tray and its 500 ms mirror. False when the desktop has no tray (stock GNOME without the
/// AppIndicator extension).
pub fn wire(state: &Entity<AppState>, cx: &mut App) -> bool {
    let jobs = state.read(cx).jobs.clone();
    let Some(handle) = tray::start(Box::new(move |a| {
        let _ = jobs.send(Msg::Tray(a));
    })) else {
        return false;
    };
    let weak = state.downgrade();
    cx.spawn(async move |cx| {
        let mut mirror = Mirror::default();
        loop {
            cx.background_executor().timer(Duration::from_millis(500)).await;
            let Some(state) = weak.upgrade() else { break };
            let (recording, secs) = cx.update(|cx| {
                let s = state.read(cx);
                (s.recording, s.rec.recorded_secs())
            });
            if let Some((title, body)) = mirror.tick(&handle, recording, secs) {
                tray::notify(&title, &body);
            }
        }
    })
    .detach();
    true
}
