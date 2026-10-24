use std::io::{Read, Write};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

use crate::engine::ffmpeg::assign_to_kill_on_close_job;

/// `Command::new(program)` that opens no console window on Windows.
pub(crate) fn command(program: &str) -> Command {
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut c = Command::new(program);
    #[cfg(windows)]
    c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    c
}

/// Runs `c` to completion with piped stdout/stderr (and `stdin` fed from a thread when given), joined to the
/// kill-on-close job. Past `timeout` the child is killed and the result is `Err(timed_out)`.
/// Returns the exit status, stdout and stderr.
pub(crate) fn run_captured(
    mut c: Command,
    stdin: Option<&[u8]>,
    timeout: Duration,
    timed_out: &str,
) -> Result<(ExitStatus, Vec<u8>, Vec<u8>), String> {
    let program = c.get_program().to_string_lossy().into_owned();
    let mut child = c
        .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => format!("{program} not found on PATH"),
            _ => format!("cannot start {program}: {e}"),
        })?;
    assign_to_kill_on_close_job(&child);
    let (stdout, stderr, stdin_pipe) = (child.stdout.take(), child.stderr.take(), child.stdin.take());
    let (out, err, status) = std::thread::scope(|s| {
        if let (Some(mut pipe), Some(data)) = (stdin_pipe, stdin) {
            // A write error means the child closed stdin early (or was killed); its exit status and stderr report why.
            s.spawn(move || {
                let _ = pipe.write_all(data);
            });
        }
        let drain = |p: Option<Box<dyn Read + Send>>| {
            p.map(|mut p| {
                s.spawn(move || {
                    let mut buf = Vec::new();
                    let _ = p.read_to_end(&mut buf);
                    buf
                })
            })
        };
        let out_t = drain(stdout.map(|p| Box::new(p) as Box<dyn Read + Send>));
        let err_t = drain(stderr.map(|p| Box::new(p) as Box<dyn Read + Send>));
        let deadline = Instant::now() + timeout;
        let status = loop {
            match child.try_wait() {
                Ok(Some(st)) => break Ok(st),
                Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
                other => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err(match other {
                        Err(e) => format!("{program} wait failed: {e}"),
                        _ => timed_out.to_string(),
                    });
                }
            }
        };
        let join = |t: Option<std::thread::ScopedJoinHandle<'_, Vec<u8>>>| t.and_then(|h| h.join().ok()).unwrap_or_default();
        (join(out_t), join(err_t), status)
    });
    Ok((status?, out, err))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deadline_error_text_is_the_callers() {
        let mut c = if cfg!(windows) { command("ping") } else { command("sleep") };
        if cfg!(windows) {
            c.args(["-n", "30", "127.0.0.1"]);
        } else {
            c.arg("30");
        }
        let r = run_captured(c, None, Duration::from_millis(200), "ffprobe timed out");
        assert_eq!(r.err().as_deref(), Some("ffprobe timed out"));
    }
}
