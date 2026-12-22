//! The commands of this app: `recorder-gpui --toggle|--pause|--screenshot|--status|--show` reach the running
//! process, window or not (a socket on Unix, named events on Windows).

use gpui::{App, Entity};
use recorder::app::{
    cli::Cmd,
    record::{pause_toggle, toggle, Ctx},
};
#[cfg(unix)]
use recorder::app::local_ctl::{serve_at, status_json, RunOnUi};
#[cfg(unix)]
use recorder::control::pipe::{ui_socket_name, Server};
#[cfg(unix)]
use recorder::control::NOT_RUNNING;
#[cfg(unix)]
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
        // the window is the app's, not the borrowed state's: `with_host` shows it
        Cmd::Show => h.0.borrow_mut().show_requested = true,
        #[cfg(unix)]
        Cmd::Status => {
            return Ok(h.read(|s| status_json(s.recording, s.paused, s.busy, &s.elapsed, &s.status)));
        }
        #[cfg(not(unix))]
        Cmd::Status => return Err(recorder::i18n::tr("--status is not available on Windows").into_owned()),
    }
    Ok(format!("{} requested", cmd.word()))
}

#[cfg(unix)]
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

#[cfg(unix)]
/// Without a usable runtime folder (or with another instance on the socket) there is no command socket and the
/// app still works.
pub fn wire(state: &Entity<AppState>, cx: &mut App) {
    match ui_socket_name().and_then(|n| serve(state, &n, cx)) {
        Ok(server) => state.update(cx, |s, _| s.server = Some(server)),
        Err(e) => eprintln!("command socket not started: {e}"),
    }
}

/// Listens for the commands of a later `recorder-gpui` process.
#[cfg(windows)]
pub fn wire(state: &Entity<AppState>, cx: &mut App) {
    const CMDS: [Cmd; 4] = [Cmd::Show, Cmd::Toggle, Cmd::Pause, Cmd::Screenshot];
    let jobs = state.read(cx).jobs.clone();
    let words = CMDS.map(Cmd::word);
    let on = move |i: usize| jobs.send(Msg::Command(CMDS[i], std::sync::mpsc::channel().0)).is_ok();
    if let Err(e) = recorder::platform::single_instance::listen(&recorder::platform::paths::app_name(), &words, on) {
        eprintln!("commands not listened for: {e}");
    }
}
