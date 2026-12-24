//! The shipped `recorder-mcp`, with no override, must reach the shipped app (`recorder-gpui`): same socket or pipe,
//! token file and settings file. The test process plays the app and names its folders as the GPUI binary does.
//! One test only: it sets the process environment and app name.
#![cfg(all(feature = "mcp", any(unix, windows)))]

use recorder::control::{pipe, wire, Response, Status};
use recorder::platform::paths;
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

#[test]
fn the_binary_reaches_the_gpui_app_over_stdio() {
    // short, for the unix socket path limit (macOS: 104 bytes)
    let root = if cfg!(unix) { std::path::PathBuf::from("/tmp") } else { std::env::temp_dir() }.join(format!("rr-mcp-{}", std::process::id()));
    let mkdir = |p: &std::path::Path| {
        let mut b = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
        b.recursive(true).create(p).unwrap();
    };
    let env = ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME", "XDG_STATE_HOME", "XDG_RUNTIME_DIR", "TMPDIR"].map(|k| (k, root.join(k)));
    for (k, dir) in &env {
        mkdir(dir);
        std::env::set_var(k, dir);
    }
    assert!(paths::set_app_name("recorder-gpui"));
    let videos = root.join("videos");
    mkdir(&videos);
    std::fs::write(videos.join("gpui-marker.mp4"), b"x").unwrap();
    let settings = paths::config_file("settings.json");
    mkdir(settings.parent().unwrap());
    std::fs::write(&settings, format!(r#"{{"output_dir":{}}}"#, serde_json::to_string(&videos).unwrap())).unwrap();
    let token_file = wire::token_path().unwrap();
    mkdir(token_file.parent().unwrap());
    wire::write_token(&token_file, TOKEN).unwrap();
    let handler: pipe::Handler = Arc::new(|_| {
        Ok(Response::Status(Status { gui_running: true, recording: false, elapsed_s: 0, engine: "ffmpeg".into(), output_name: None, started_by_agent: false, game: None, recording_game: false, busy: false }))
    });
    let name = pipe::pipe_name().unwrap();
    let server = pipe::serve_with(&name, Arc::new(Mutex::new(TOKEN.to_string())), handler, pipe::Config::default(), Arc::new(AtomicBool::new(false))).unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_recorder-mcp"))
        .env_remove("RECORDER_MCP_PIPE")
        .env_remove("RECORDER_MCP_TOKEN_FILE")
        .env_remove("RECORDER_MCP_SETTINGS")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut ask = |message: &str| {
        writeln!(stdin, "{message}").unwrap();
        lines.next().expect("a reply").unwrap()
    };
    ask(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}"#);
    let status = ask(r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"status","arguments":{}}}"#);
    let list = ask(r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"list_recordings","arguments":{}}}"#);
    drop(stdin);
    let _ = child.wait();
    let _ = server.stop();
    let _ = std::fs::remove_dir_all(&root);
    assert!(status.contains(r#""gui_running":true"#), "{status}");
    assert!(list.contains("gpui-marker.mp4"), "{list}");
}
