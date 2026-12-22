//! The user's own command socket (`ui.sock`): `--toggle`, `--pause`, `--screenshot`, `--status` reach the running
//! window through it. No token: peer uid only (see `control::ipc::unix_socket`).

use super::cli::Cmd;
use crate::control::pipe::{serve_local, Config, Server};
use crate::control::NOT_RUNNING;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub type Act = Arc<dyn Fn(Cmd) -> Result<String, String> + Send + Sync>;

/// Where the UI thread sends its answer.
pub type Reply = std::sync::mpsc::Sender<Result<String, String>>;
/// Hands a command to the UI thread, which answers on the `Reply`. `Err`: the UI is gone.
pub type RunOnUi = Arc<dyn Fn(Cmd, Reply) -> Result<(), String> + Send + Sync>;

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

/// The reply to `--status`.
pub fn status_json(recording: bool, paused: bool, busy: bool, elapsed: &str, status: &str) -> String {
    serde_json::json!({
        "recording": recording,
        "paused": paused,
        "busy": busy,
        "elapsed": elapsed,
        "status": status,
    })
    .to_string()
}

const UI_TIMEOUT: Duration = Duration::from_secs(5);

/// Serves the command socket `name`. The serving thread hands each command to `run` and waits for the answer
/// (at most 5 s, and not past shutdown).
pub fn serve_at(name: &str, run: RunOnUi) -> Result<Server, String> {
    let closing = Arc::new(AtomicBool::new(false));
    let stop = closing.clone();
    let act: Act = Arc::new(move |cmd| {
        let (tx, rx) = std::sync::mpsc::channel();
        run(cmd, tx).map_err(|_| NOT_RUNNING.to_string())?;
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

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn status_json_has_exactly_the_five_keys() {
        let v: serde_json::Value = serde_json::from_str(&status_json(true, false, false, "00:00:03", "x")).unwrap();
        let o = v.as_object().unwrap();
        let mut keys: Vec<&str> = o.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["busy", "elapsed", "paused", "recording", "status"]);
        assert_eq!((o["recording"].as_bool(), o["elapsed"].as_str(), o["status"].as_str()), (Some(true), Some("00:00:03"), Some("x")));
    }
}
