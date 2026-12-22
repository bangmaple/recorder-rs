//! The user's own command socket (`ui.sock`): `--toggle`, `--pause`, `--screenshot`, `--status` of `recorder-rs`
//! reach the running window through it. No token: peer uid only (see `control::ipc::unix_socket`).

use crate::App;
use recorder::app::cli::Cmd;
use recorder::app::local_ctl::{serve_at, status_json, RunOnUi};
use recorder::control::pipe::{ui_socket_name, Server};
use recorder::control::NOT_RUNNING;
use slint::ComponentHandle;
use std::sync::{Arc, Mutex};

/// Runs on the UI thread: the same callbacks the buttons and (later) the shortcuts use.
fn on_ui_thread(ui: &App, cmd: Cmd) -> Result<String, String> {
    match cmd {
        Cmd::Toggle => ui.invoke_toggle_record(),
        Cmd::Pause => ui.invoke_toggle_pause(),
        Cmd::Screenshot => ui.invoke_take_screenshot(false),
        Cmd::Show => ui.window().show().map_err(|e| e.to_string())?,
        Cmd::Status => {
            return Ok(status_json(ui.get_recording(), ui.get_paused(), ui.get_busy(), &ui.get_elapsed(), &ui.get_status()))
        }
    }
    Ok(format!("{} requested", cmd.word()))
}

/// Serves the command socket `name` for `ui`: each command runs on the UI thread.
pub fn wire_at(ui: &App, name: &str) -> Result<Server, String> {
    let weak = Mutex::new(ui.as_weak());
    let run: RunOnUi = Arc::new(move |cmd, tx| {
        let w = weak.lock().unwrap_or_else(|e| e.into_inner()).clone();
        slint::invoke_from_event_loop(move || {
            let _ = tx.send(w.upgrade().ok_or_else(|| NOT_RUNNING.to_string()).and_then(|ui| on_ui_thread(&ui, cmd)));
        })
        .map_err(|_| NOT_RUNNING.to_string())
    });
    serve_at(name, run)
}

/// Starts `ui.sock` for the running app; without a usable runtime folder (or with another instance on it) there is no
/// command socket and the window still works. The reason goes to stderr.
pub fn wire(ui: &App) -> Option<Server> {
    match ui_socket_name().and_then(|n| wire_at(ui, &n)) {
        Ok(s) => Some(s),
        Err(e) => {
            eprintln!("command socket not started: {e}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::record::fake::{app, pump_until};
    use crate::ui::test_support::pump_lock;
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    use std::rc::Rc;
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    use std::time::Duration;
    
    #[test]
    fn socket_commands_reach_the_window_callbacks_and_status_reads_it() {
        let _p = pump_lock();
        let d = std::env::temp_dir().join(format!("rs-localctl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::DirBuilder::new().mode(0o700).create(&d).unwrap();
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700)).unwrap();
        let name = d.join("ui.sock").to_string_lossy().into_owned();
        let (ui, _ctx, _counts) = app();
        let (toggles, pauses, shots) = (Rc::new(AtomicUsize::new(0)), Rc::new(AtomicUsize::new(0)), Rc::new(AtomicUsize::new(0)));
        let t = toggles.clone();
        ui.on_toggle_record(move || { t.fetch_add(1, SeqCst); });
        let p = pauses.clone();
        ui.on_toggle_pause(move || { p.fetch_add(1, SeqCst); });
        let s = shots.clone();
        ui.on_take_screenshot(move |region| { assert!(!region); s.fetch_add(1, SeqCst); });
        let server = wire_at(&ui, &name).unwrap();
        let call = |c: Cmd| {
            let n = name.clone();
            let h = std::thread::spawn(move || recorder::control::pipe::call_local(&n, &recorder::app::cli::request(c), Duration::from_secs(10)));
            pump_until(|| h.is_finished());
            h.join().unwrap().unwrap()
        };
        assert_eq!(call(Cmd::Toggle), r#"{"Ok":"toggle requested"}"#);
        assert_eq!(call(Cmd::Pause), r#"{"Ok":"pause requested"}"#);
        assert_eq!(call(Cmd::Screenshot), r#"{"Ok":"screenshot requested"}"#);
        assert_eq!((toggles.load(SeqCst), pauses.load(SeqCst), shots.load(SeqCst)), (1, 1, 1));
        let st: Result<String, String> = serde_json::from_str(&call(Cmd::Status)).unwrap();
        let v: serde_json::Value = serde_json::from_str(&st.unwrap()).unwrap();
        assert_eq!((v["recording"].as_bool(), v["paused"].as_bool()), (Some(false), Some(false)), "{v}");
        assert!(v["elapsed"].is_string() && v["status"].is_string(), "{v}");
        drop(server);
        let _ = std::fs::remove_dir_all(&d);
    }
}
