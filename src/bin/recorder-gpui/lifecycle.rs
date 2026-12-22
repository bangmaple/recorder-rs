//! The window may close and reopen while the app and its recording go on; quitting runs the shared shutdown order.

use std::time::Duration;

use gpui::{App, Entity, QuitMode};
use recorder::app::shutdown::{shutdown, ShutdownSteps};

use crate::{host::UiHost, shell, state::AppState};

/// The most the closing sequence waits for the transcript worker.
const TRANSCRIPT_LIMIT: Duration = Duration::from_secs(2);

/// With a tray the app outlives its window; without one a closed window would leave it unreachable.
pub fn quit_mode(tray: bool) -> QuitMode {
    if tray {
        QuitMode::Explicit
    } else {
        QuitMode::LastWindowClosed
    }
}

/// Forgets a closed window and runs the shutdown at quit.
pub fn wire(state: &Entity<AppState>, cx: &mut App) {
    let weak = state.downgrade();
    cx.on_window_closed(move |cx, id| {
        let _ = weak.update(cx, |s, _| {
            if s.window.is_some_and(|w| w.window_id() == id) {
                s.window = None;
            }
        });
    })
    .detach();
    let state = state.clone();
    cx.on_app_quit(move |cx| {
        // blocking work belongs here: only the returned future is cut short
        on_quit(&state, cx);
        async {}
    })
    .detach();
}

/// Activates the open window, else opens one. Never two.
#[cfg_attr(windows, allow(dead_code))]
pub fn show(state: &Entity<AppState>, cx: &mut App) {
    if let Some(window) = state.read(cx).window {
        if window.update(cx, |_, window, _| window.activate_window()).is_ok() {
            return;
        }
    }
    if state.read(cx).opening {
        return;
    }
    state.update(cx, |s, _| s.opening = true);
    let opened = shell::open(state.clone(), cx);
    let weak = state.downgrade();
    cx.spawn(async move |cx| {
        let result = opened.await;
        let _ = weak.update(cx, |s, _| {
            s.opening = false;
            match result {
                Ok(window) => s.window = Some(window),
                // the app keeps running: the tray and the CLI can still stop a recording
                Err(e) => eprintln!("recorder-gpui: cannot open a window: {e}"),
            }
        });
    })
    .detach();
}

/// The most the closing sequence waits for a cancelled agent job.
const JOB_LIMIT: Duration = Duration::from_secs(5);

struct Exit<'a>(&'a mut AppState);

impl ShutdownSteps for Exit<'_> {
    fn hide_outline(&mut self) {
        recorder::app::area_select::hide_outline();
    }
    fn stop_overlays(&mut self) {
        recorder::app::session_hooks::exit();
        self.0.devices.picker.cancel();
    }
    fn save_settings(&mut self) {
        self.0.save_at_exit();
    }
    fn around_jobs(&mut self, inner: &mut dyn FnMut(&mut Self)) {
        self.0.transcriber.cancel_all();
        let agents = self.0.agents.dispatcher.clone();
        if let Some(d) = &agents {
            d.jobs.cancel();
        }
        inner(self);
        if let Some(d) = &agents {
            d.jobs.cancel_and_wait(JOB_LIMIT);
        }
        self.0.transcriber.join_bounded(TRANSCRIPT_LIMIT);
    }
    fn refuse_agents(&mut self) {
        let (Some(mcp), d) = (self.0.agents.mcp.clone(), self.0.agents.dispatcher.clone()) else { return };
        mcp.borrow_mut().shutdown(d.as_deref(), Some(&UiHost::new(self.0)));
    }
    fn stop_recorder(&mut self) {
        let ctx = self.0.rec.clone();
        ctx.shutdown(&UiHost::new(self.0));
    }
    fn stop_updater(&mut self) {
        self.0.update_shutdown();
    }
    fn release(&mut self) {
        #[cfg(unix)]
        drop(self.0.server.take());
    }
}

/// Finalises a running recording before the process goes.
pub fn on_quit(state: &Entity<AppState>, cx: &mut App) {
    // editor jobs and downloads are cancelled first and waited for after the recorder and settings
    state.update(cx, |s, _| {
        s.shutdown_around(|s| shutdown(&mut Exit(s)));
        // last: the new process is detached and never in our kill-on-close job
        s.update_relaunch();
    });
}
