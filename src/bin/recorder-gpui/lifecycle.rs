//! The window may close and reopen while the app and its recording go on; quitting runs the shared shutdown order.

use std::time::Duration;

use gpui::{App, Entity, KeyBinding, PromptButton, PromptLevel, QuitMode, Window};
use recorder::i18n::tr;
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
        let asked = weak.update(cx, |s, _| {
            s.opening = false;
            match result {
                Ok(window) => s.window = Some(window),
                // the app keeps running: the tray and the CLI can still stop a recording
                Err(e) => eprintln!("recorder-gpui: cannot open a window: {e}"),
            }
            s.window.is_some() && std::mem::take(&mut s.quit_asked)
        });
        // the tray's Quit waited for this window to ask in
        if matches!(asked, Ok(true)) {
            if let Some(state) = weak.upgrade() {
                cx.update(|cx| request_quit(&state, cx));
            }
        }
    })
    .detach();
}

/// The most the closing sequence waits for a cancelled agent job or workflow step.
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
        self.0.runner.cancel_all();
        let agents = self.0.agents.dispatcher.clone();
        if let Some(d) = &agents {
            d.jobs.cancel();
        }
        inner(self);
        if let Some(d) = &agents {
            d.jobs.cancel_and_wait(JOB_LIMIT);
        }
        self.0.runner.join_bounded(JOB_LIMIT);
        self.0.transcriber.join_bounded(TRANSCRIPT_LIMIT);
    }
    fn refuse_agents(&mut self) {
        #[cfg(feature = "remote")]
        crate::remote::stop(self.0);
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
        recorder::platform::clipboard::hand_over();
        // last: the new process is detached and never in our kill-on-close job
        s.update_relaunch();
    });
}

gpui::actions!(recorder, [Quit]);

/// Cmd+Q: there is no menu bar, so nothing quits the app without this binding.
pub fn wire_quit_key(state: &Entity<AppState>, cx: &mut App) {
    cx.bind_keys([KeyBinding::new("cmd-q", Quit, None)]);
    let state = state.clone();
    cx.on_action(move |_: &Quit, cx| request_quit(&state, cx));
}

/// Quit from a key or the tray: asks first while an export runs, in a window (opened if the app sits in the tray).
pub fn request_quit(state: &Entity<AppState>, cx: &mut App) {
    let state = state.clone();
    // a key action runs inside the window's own update
    cx.defer(move |cx| {
        if !state.read(cx).ed.export.view.exporting {
            return cx.quit();
        }
        let window = state.read(cx).window;
        let asked = window.and_then(|w| {
            w.update(cx, |_, window, cx| {
                window.activate_window();
                may_close(&state, true, window, cx)
            })
            .ok()
        });
        match asked {
            Some(true) => cx.quit(),
            Some(false) => {}
            None => {
                state.update(cx, |s, _| s.quit_asked = true);
                show(&state, cx);
            }
        }
    });
}

/// False while closing would end a running export: the question is up, and its answer closes (or quits). `quit`: the
/// app is asked to go, not only its window, which a tray keeps running without.
pub fn may_close(state: &Entity<AppState>, quit: bool, window: &mut Window, cx: &mut App) -> bool {
    let s = state.read(cx);
    if !s.ed.export.view.exporting || (s.tray && !quit) {
        return true;
    }
    let answer = window.prompt(
        PromptLevel::Warning,
        &tr("An export is running"),
        Some(&tr("Closing now cancels it.")),
        &[PromptButton::cancel(tr("Keep exporting")), PromptButton::new(tr("Stop export and close"))],
        cx,
    );
    let (handle, state) = (window.window_handle(), state.clone());
    cx.spawn(async move |cx| {
        if answer.await == Ok(1) {
            cx.update(|cx| {
                state.update(cx, |s, cx| s.cancel_export(cx));
                if quit {
                    cx.quit();
                } else {
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                }
            });
        }
    })
    .detach();
    false
}
