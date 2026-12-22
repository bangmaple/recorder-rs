//! The command socket of this app: `recorder-gpui --toggle|--pause|--screenshot|--status` reach the running
//! process through it, window or not.

use gpui::{App, Entity};
use recorder::app::{
    cli::Cmd,
    local_ctl::{serve_at, status_json, RunOnUi},
    record::{pause_toggle, toggle, Ctx},
};
use recorder::control::pipe::{ui_socket_name, Server};
use recorder::control::NOT_RUNNING;
use std::sync::{Arc, Mutex};

use crate::{
    host::{Msg, UiHost},
    state::AppState,
};

/// Runs one command and words its reply.
pub fn on_ui_thread(h: &UiHost, c: &Ctx, cmd: Cmd) -> Result<String, String> {
    match cmd {
        Cmd::Toggle => toggle(h, c),
        Cmd::Pause => {
            let _ = pause_toggle(h, c); // the status line says why not
        }
        Cmd::Screenshot => h.take_shot(false),
        Cmd::Status => {
            return Ok(h.read(|s| status_json(s.recording, s.paused, s.busy, &s.elapsed, &s.status)));
        }
    }
    Ok(format!("{} requested", cmd.word()))
}

/// Serves the command socket `name`; each command runs on the UI thread.
pub fn serve(state: &Entity<AppState>, name: &str, cx: &mut App) -> Result<Server, String> {
    let jobs = Mutex::new(state.read(cx).jobs.clone());
    let run: RunOnUi = Arc::new(move |cmd, reply| {
        jobs.lock()
            .unwrap_or_else(|e| e.into_inner())
            .send(Msg::Command(cmd, reply))
            .map_err(|_| NOT_RUNNING.to_string())
    });
    serve_at(name, run)
}

/// Without a usable runtime folder (or with another instance on the socket) there is no command socket and the
/// app still works.
pub fn wire(state: &Entity<AppState>, cx: &mut App) {
    match ui_socket_name().and_then(|n| serve(state, &n, cx)) {
        Ok(server) => state.update(cx, |s, _| s.server = Some(server)),
        Err(e) => eprintln!("command socket not started: {e}"),
    }
}
