// The tools live in `recorder::mcp_tools`; this binary is the stdio transport in front of the app's pipe.
//
// stdout carries only protocol bytes: nothing here prints to stdout, diagnostics go to stderr and never contain the token.

pub use recorder::mcp_tools::*;

use recorder::control::{pipe, wire};
use recorder::settings::Settings;
use std::path::PathBuf;
use std::sync::Arc;

/// The longest stdin line accepted. rmcp's line codec buffers a line without any limit, so a client (or a bug) that
/// never sends a newline would grow this process until the machine runs out of memory; real MCP messages are far smaller.
const MAX_LINE: usize = 1 << 20;

/// stdin that reports its own end of file, so `main` can leave without waiting for rmcp to drain, and that fails
/// (which ends the server like an end of file) once a line is longer than `MAX_LINE`. The third field counts the bytes
/// since the last newline.
struct EofWatch<R>(R, Arc<tokio::sync::Notify>, usize);

impl<R: tokio::io::AsyncRead + Unpin> tokio::io::AsyncRead for EofWatch<R> {
    fn poll_read(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>, buf: &mut tokio::io::ReadBuf<'_>) -> std::task::Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let mut r = std::pin::Pin::new(&mut self.0).poll_read(cx, buf);
        if matches!(r, std::task::Poll::Ready(Ok(()))) {
            for b in &buf.filled()[before..] {
                self.2 = if *b == 10 { 0 } else { self.2 + 1 };
            }
            if self.2 > MAX_LINE {
                r = std::task::Poll::Ready(Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "stdin line too long")));
            }
        }
        if matches!(&r, std::task::Poll::Ready(Ok(())) if buf.filled().len() == before) || matches!(&r, std::task::Poll::Ready(Err(_))) {
            self.1.notify_one();
        }
        r
    }
}

/// Debug builds (tests) may redirect the pipe, token file and settings file; release builds do not contain this code.
#[cfg(debug_assertions)]
fn override_or(var: &str, real: PathBuf) -> PathBuf {
    match std::env::var_os(var) {
        Some(v) => {
            eprintln!("recorder-mcp: debug override {var} active");
            PathBuf::from(v)
        }
        None => real,
    }
}

#[cfg(not(debug_assertions))]
fn override_or(_var: &str, real: PathBuf) -> PathBuf {
    real
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> std::process::ExitCode {
    use rmcp::ServiceExt;
    // first: the pipe, token file and settings below are the GPUI app's, not the Slint app's
    recorder::platform::paths::use_gpui_app_name();
    let pipe = match pipe::pipe_name() {
        Ok(p) => PathBuf::from(p),
        Err(e) => {
            eprintln!("recorder-mcp: {e}");
            return std::process::ExitCode::FAILURE;
        }
    };
    let pipe = override_or("RECORDER_MCP_PIPE", pipe).to_string_lossy().into_owned();
    let token_file = match wire::token_path() {
        Ok(p) => override_or("RECORDER_MCP_TOKEN_FILE", p),
        Err(e) => match override_or("RECORDER_MCP_TOKEN_FILE", PathBuf::new()) {
            p if !p.as_os_str().is_empty() => p,
            _ => {
                eprintln!("recorder-mcp: {e}");
                return std::process::ExitCode::FAILURE;
            }
        },
    };
    let settings = override_or("RECORDER_MCP_SETTINGS", Settings::default_path());
    let server = RecorderMcp::new(Settings::peek(&settings).output_dir, pipe, token_file).with_settings(settings);
    let (stdin, stdout) = rmcp::transport::stdio();
    let eof = Arc::new(tokio::sync::Notify::new());
    match server.serve((EofWatch(stdin, eof.clone(), 0), stdout)).await {
        Ok(running) => {
            // rmcp waits up to 5 s for in-flight handlers after stdin closes, and dropping the runtime waits for a
            // blocking pipe call. The agent is gone, so leave at once: exiting closes the pipe handle, the app sees
            // the client gone and a late Allow starts nothing.
            tokio::select! {
                _ = running.waiting() => {}
                _ = eof.notified() => {}
            }
            std::process::exit(0)
        }
        Err(e) => {
            eprintln!("recorder-mcp: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}
