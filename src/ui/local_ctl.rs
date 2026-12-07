//! The user's own command socket (`ui.sock`): `--toggle`, `--pause`, `--screenshot`, `--status` of `recorder-rs`
//! reach the running window through it. No token: peer uid only (see `control::ipc::unix_socket`).

use crate::cli::Cmd;
use crate::App;
use slint::ComponentHandle;
use recorder::control::pipe::{serve_local, ui_socket_name, Config, Server};
use recorder::control::NOT_RUNNING;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub type Act = Arc<dyn Fn(Cmd) -> Result<String, String> + Send + Sync>;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Frame {
    cmd: String,
}

/// One request frame to one reply frame; whatever is not exactly `{"cmd":"<word>"}` gets the fixed error.
pub fn handle(frame: &str, act: &Act) -> String {
    let reply: Result<String, String> = match serde_json::from_str::<Frame>(frame).ok().and_then(|f| Cmd::from_word(&f.cmd)) {
        Some(c) => act(c),
        None => Err("bad request".into()),
    };
    serde_json::to_string(&reply).unwrap_or_else(|_| r#"{"Err":"internal error"}"#.into())
}

const UI_TIMEOUT: Duration = Duration::from_secs(5);

/// Runs on the UI thread: the same callbacks the buttons and (later) the shortcuts use.
fn on_ui_thread(ui: &App, cmd: Cmd) -> Result<String, String> {
    match cmd {
        Cmd::Toggle => ui.invoke_toggle_record(),
        Cmd::Pause => ui.invoke_toggle_pause(),
        Cmd::Screenshot => ui.invoke_take_screenshot(false),
        Cmd::Status => {
            return Ok(serde_json::json!({
                "recording": ui.get_recording(),
                "paused": ui.get_paused(),
                "busy": ui.get_busy(),
                "elapsed": ui.get_elapsed().to_string(),
                "status": ui.get_status().to_string(),
            })
            .to_string())
        }
    }
    Ok(format!("{} requested", cmd.word()))
}

/// Serves the command socket `name` for `ui`. The serving thread hands each command to the UI thread and waits for its answer
/// (at most 5 s, and not past shutdown).
pub fn wire_at(ui: &App, name: &str) -> Result<Server, String> {
    let weak = Mutex::new(ui.as_weak());
    let closing = Arc::new(AtomicBool::new(false));
    let stop = closing.clone();
    let act: Act = Arc::new(move |cmd| {
        let (tx, rx) = std::sync::mpsc::channel();
        let w = weak.lock().unwrap_or_else(|e| e.into_inner()).clone();
        slint::invoke_from_event_loop(move || {
            let _ = tx.send(w.upgrade().ok_or_else(|| NOT_RUNNING.to_string()).and_then(|ui| on_ui_thread(&ui, cmd)));
        })
        .map_err(|_| NOT_RUNNING.to_string())?;
        let start = Instant::now();
        loop {
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(r) => return r,
                Err(RecvTimeoutError::Timeout) if !stop.load(Ordering::SeqCst) && start.elapsed() < UI_TIMEOUT => {}
                Err(_) => return Err("the window did not answer".into()),
            }
        }
    });
    serve_local(name, Arc::new(move |f| handle(f, &act)), Config::default(), closing)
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
            let h = std::thread::spawn(move || recorder::control::pipe::call_local(&n, &crate::cli::request(c), Duration::from_secs(10)));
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

    fn act() -> Act {
        Arc::new(|c| match c {
            Cmd::Status => Ok("{\"recording\":false}".into()),
            Cmd::Toggle => Err("Busy".into()),
            _ => Ok("done".into()),
        })
    }

    #[test]
    fn handle_maps_commands_to_replies_and_junk_to_a_fixed_error() {
        assert_eq!(handle(r#"{"cmd":"pause"}"#, &act()), r#"{"Ok":"done"}"#);
        assert_eq!(handle(r#"{"cmd":"toggle"}"#, &act()), r#"{"Err":"Busy"}"#);
        assert_eq!(handle(r#"{"cmd":"status"}"#, &act()), r#"{"Ok":"{\"recording\":false}"}"#);
        for bad in ["", "nope", r#"{"cmd":"rm_rf"}"#, r#"{"cmd":"toggle","x":1}"#, r#"{"command":"toggle"}"#, r#"[1]"#] {
            assert_eq!(handle(bad, &act()), r#"{"Err":"bad request"}"#, "{bad}");
        }
    }
}
