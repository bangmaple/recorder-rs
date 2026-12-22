//! `recorder-rs --toggle|--pause|--screenshot|--status|--show`: the process acts as a client of the running app, prints
//! the reply and exits (0 = done, 1 = failed). Unix talks over `ui.sock`; Windows sets the running app's named events,
//! which carry no reply (so no `--status` there). A plain second launch sends `show` the same way.

#[cfg(unix)]
use std::io::Write;
use std::time::Duration;

use crate::control::NOT_RUNNING;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cmd {
    Toggle,
    Pause,
    Screenshot,
    Status,
    Show,
}

const FLAGS: [(&str, Cmd, &str); 5] = [
    ("--toggle", Cmd::Toggle, "toggle"),
    ("--pause", Cmd::Pause, "pause"),
    ("--screenshot", Cmd::Screenshot, "screenshot"),
    ("--status", Cmd::Status, "status"),
    ("--show", Cmd::Show, "show"),
];

impl Cmd {
    pub fn word(self) -> &'static str {
        FLAGS.iter().find(|f| f.1 == self).map_or("", |f| f.2)
    }

    pub fn from_word(w: &str) -> Option<Cmd> {
        FLAGS.iter().find(|f| f.2 == w).map(|f| f.1)
    }
}

fn usage() -> String {
    format!("usage: {} [--toggle | --pause | --screenshot | --status | --show]\n  no option: start the app; one option: tell the running app and exit", crate::platform::paths::app_name())
}

/// The arguments the app understands: non-UTF-8 ones cannot be a flag of ours and are ignored, not a panic at launch.
pub fn utf8_args(args: impl Iterator<Item = std::ffi::OsString>) -> Vec<String> {
    args.filter_map(|a| a.into_string().ok()).collect()
}

/// `Ok(None)`: no command flag, start the app as usual. Two flags at once, or an option we do not know, is an error
/// (the text is the usage; a typo or `--help` must not start a GUI).
pub fn parse(args: &[String]) -> Result<Option<Cmd>, String> {
    if let Some(bad) = args.iter().find(|a| a.starts_with('-') && !FLAGS.iter().any(|f| f.0 == a.as_str())) {
        return Err(format!("unknown option {bad}\n{}", usage()));
    }
    let mut found = args.iter().filter_map(|a| FLAGS.iter().find(|f| f.0 == a).map(|f| f.1));
    match (found.next(), found.next()) {
        (Some(_), Some(_)) => Err("give one command at a time: --toggle, --pause, --screenshot, --status or --show".into()),
        (c, _) => Ok(c),
    }
}

pub fn request(cmd: Cmd) -> String {
    format!(r#"{{"cmd":"{}"}}"#, cmd.word())
}

#[cfg(unix)]
/// Sends `cmd` to the socket at `socket`; the reply text goes to `out` (exit 0) or the reason to `err` (exit 1).
pub fn run_at(socket: &str, cmd: Cmd, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let reply = crate::control::pipe::call_local(socket, &request(cmd), Duration::from_secs(10));
    let verdict = reply.and_then(|r| serde_json::from_str::<Result<String, String>>(&r).map_err(|_| "unreadable reply".to_string()).and_then(|v| v));
    match verdict {
        Ok(text) => {
            let _ = writeln!(out, "{text}");
            0
        }
        Err(e) => {
            let _ = writeln!(err, "{e}");
            1
        }
    }
}

/// `Some(exit code)` when `args` hold a command (the caller exits with it), `None` to start the app.
pub fn run(args: &[String]) -> Option<i32> {
    let cmd = match parse(args) {
        Ok(Some(c)) => c,
        Ok(None) => return None,
        Err(e) => {
            eprintln!("{e}");
            return Some(2);
        }
    };
    #[cfg(unix)]
    match crate::control::pipe::ui_socket_name() {
        Ok(n) => Some(run_at(&n, cmd, &mut std::io::stdout(), &mut std::io::stderr())),
        Err(e) => {
            eprintln!("{e}");
            Some(1)
        }
    }
    #[cfg(not(unix))]
    match send(cmd) {
        Ok(()) => Some(0),
        Err(e) => {
            eprintln!("{e}");
            Some(1)
        }
    }
}

/// One command to the running app, silently.
fn send(cmd: Cmd) -> Result<(), String> {
    #[cfg(unix)]
    {
        let n = crate::control::pipe::ui_socket_name()?;
        run_at(&n, cmd, &mut std::io::sink(), &mut std::io::sink()).eq(&0).then_some(()).ok_or_else(|| NOT_RUNNING.to_string())
    }
    #[cfg(not(unix))]
    {
        if cmd == Cmd::Status {
            return Err("--status is not available on Windows".into());
        }
        crate::platform::single_instance::signal(&crate::platform::paths::app_name(), cmd.word()).then_some(()).ok_or_else(|| NOT_RUNNING.to_string())
    }
}

/// `first`: this process got the instance lock. When it did not, the running app is asked to show its window (it may
/// still be starting, so for up to `tries` tenths of a second); true when it did and this process should exit. An app
/// that never answers does not keep this one from starting.
fn hand_over(first: bool, tries: u32, mut show: impl FnMut() -> Result<(), String>) -> bool {
    !first
        && (0..tries).any(|_| {
            let shown = show().is_ok();
            if !shown {
                std::thread::sleep(Duration::from_millis(100));
            }
            shown
        })
}

/// A plain launch (no command): true when this app already runs and was asked to show its window.
pub fn second_launch() -> bool {
    let first = crate::platform::single_instance::lock(&format!("Local\\{}-instance", crate::platform::paths::app_name()));
    hand_over(first, 30, || send(Cmd::Show))
}

#[cfg(test)]
mod hand_over_tests {
    use super::hand_over;

    #[test]
    fn only_a_second_instance_that_is_answered_exits() {
        let mut calls = 0;
        assert!(!hand_over(true, 3, || panic!("the first instance asks nobody")));
        // the holder is still starting: the second try reaches it
        assert!(hand_over(false, 3, || {
            calls += 1;
            (calls == 2).then_some(()).ok_or_else(String::new)
        }));
        assert_eq!(calls, 2);
        // a holder that never answers: start anyway rather than never
        assert!(!hand_over(false, 1, || Err(String::new())));
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::control::pipe::{serve_local, LocalHandler};
    use crate::control::NOT_RUNNING;
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;
    use std::time::Duration;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    fn sock(tag: &str) -> (std::path::PathBuf, String) {
        let d = std::env::temp_dir().join(format!("rs-cli-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::DirBuilder::new().mode(0o700).create(&d).unwrap();
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700)).unwrap();
        let n = d.join("ui.sock").to_string_lossy().into_owned();
        (d, n)
    }

    #[test]
    fn flags_parse_to_commands_and_anything_else_starts_the_app() {
        assert_eq!(parse(&args(&["--toggle"])), Ok(Some(Cmd::Toggle)));
        assert_eq!(parse(&args(&["--pause"])), Ok(Some(Cmd::Pause)));
        assert_eq!(parse(&args(&["--screenshot"])), Ok(Some(Cmd::Screenshot)));
        assert_eq!(parse(&args(&["--status"])), Ok(Some(Cmd::Status)));
        assert_eq!(parse(&args(&[])), Ok(None));
        assert_eq!(parse(&args(&["file.txt"])), Ok(None), "a plain argument is not an option");
        assert!(parse(&args(&["--toggle", "--pause"])).is_err(), "one command at a time");
        assert_eq!(request(Cmd::Toggle), r#"{"cmd":"toggle"}"#);
        assert_eq!(request(Cmd::Status), r#"{"cmd":"status"}"#);
    }

    #[test]
    fn unknown_options_print_usage_and_exit_2_instead_of_starting_the_app() {
        for bad in [&["--help"][..], &["--stauts"], &["-h"], &["--toggle", "--bogus"]] {
            let e = parse(&args(bad)).unwrap_err();
            assert!(e.contains("unknown option") && e.contains("usage:") && e.contains("--toggle"), "{e}");
            assert_eq!(run(&args(bad)), Some(2), "{bad:?}");
        }
    }

    #[test]
    fn non_utf8_arguments_are_dropped_not_a_panic() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        let a = vec![OsString::from("--toggle"), OsString::from_vec(vec![0x66, 0xff, 0xfe]), OsString::from("x")];
        assert_eq!(utf8_args(a.into_iter()), vec!["--toggle".to_string(), "x".to_string()]);
    }

    #[test]
    fn cli_toggle_roundtrip() {
        let (d, n) = sock("toggle");
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let s2 = seen.clone();
        let h: LocalHandler = Arc::new(move |frame| {
            s2.lock().unwrap().push(frame.to_string());
            r#"{"Ok":"toggled"}"#.into()
        });
        let srv = serve_local(&n, h, Default::default(), Arc::new(AtomicBool::new(false))).unwrap();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        assert_eq!(run_at(&n, Cmd::Toggle, &mut out, &mut err), 0);
        assert_eq!(String::from_utf8(out).unwrap(), "toggled\n");
        assert!(err.is_empty());
        assert_eq!(*seen.lock().unwrap(), vec![r#"{"cmd":"toggle"}"#.to_string()]);
        srv.stop().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn cli_reports_an_error_reply_and_a_missing_app_with_exit_1() {
        let (d, n) = sock("err");
        let (mut out, mut err) = (Vec::new(), Vec::new());
        assert_eq!(run_at(&n, Cmd::Status, &mut out, &mut err), 1);
        assert!(out.is_empty());
        assert_eq!(String::from_utf8(err).unwrap(), format!("{NOT_RUNNING}\n"));
        let h: LocalHandler = Arc::new(|_| r#"{"Err":"Busy"}"#.into());
        let srv = serve_local(&n, h, Default::default(), Arc::new(AtomicBool::new(false))).unwrap();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        assert_eq!(run_at(&n, Cmd::Pause, &mut out, &mut err), 1);
        assert_eq!((String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap()), (String::new(), "Busy\n".to_string()));
        let h2: LocalHandler = Arc::new(|_| "not json".into());
        srv.stop().unwrap();
        let srv = serve_local(&n, h2, Default::default(), Arc::new(AtomicBool::new(false))).unwrap();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        assert_eq!(run_at(&n, Cmd::Pause, &mut out, &mut err), 1);
        assert_eq!(String::from_utf8(err).unwrap(), "unreadable reply\n");
        srv.stop().unwrap();
        let _ = std::fs::remove_dir_all(&d);
        let _ = Duration::ZERO;
    }
}
