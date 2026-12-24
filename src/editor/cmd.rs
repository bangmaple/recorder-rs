use std::io::{Read, Write};
use crate::platform::process::SpawnTied;
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

use crate::engine::ffmpeg::assign_to_kill_on_close_job;

/// Windows creation flag: the child runs below normal priority, so it does not slow a recording that runs meanwhile.
#[cfg(windows)]
pub(crate) const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
/// Creation flags of every helper child (ffprobe, whisper, curl, the encoder probe): no console window, normal priority.
#[cfg(windows)]
pub(crate) const NO_WINDOW_FLAGS: u32 = crate::engine::CREATE_NO_WINDOW;
/// Creation flags of the export ffmpeg children only (the preview sets the same pair itself).
#[cfg(windows)]
pub(crate) const EXPORT_FLAGS: u32 = NO_WINDOW_FLAGS | BELOW_NORMAL_PRIORITY_CLASS;

/// `Command::new(program)` that opens no console window on Windows.
pub(crate) fn command(program: &str) -> Command {
    let mut c = Command::new(crate::platform::tools::program(program));
    crate::platform::process::no_window(&mut c);
    c
}

/// `command` for an export ffmpeg: also below normal priority (Windows; on unix nice 10, set in the child before exec,
/// since a thread's priority is not inherited by the process the spawner starts).
pub(crate) fn export_command(program: &str) -> Command {
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut c = Command::new(crate::platform::tools::program(program));
    #[cfg(windows)]
    c.creation_flags(EXPORT_FLAGS);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: the closure runs between fork and exec and calls only setpriority (async-signal-safe); it allocates
        // nothing. Lowering the priority is best effort: a failure leaves the child at the parent's priority.
        unsafe {
            c.pre_exec(|| {
                let _ = libc::setpriority(libc::PRIO_PROCESS, 0, 10);
                Ok(())
            });
        }
    }
    c
}

/// Runs `c` to completion with piped stdout/stderr (and `stdin` fed from a thread when given), joined to the
/// kill-on-close job. Past `timeout` the child is killed and the result is `Err(timed_out)`.
/// Returns the exit status, stdout and stderr.
pub(crate) fn run_captured(
    c: Command,
    stdin: Option<&[u8]>,
    timeout: Duration,
    timed_out: &str,
) -> Result<(ExitStatus, Vec<u8>, Vec<u8>), String> {
    run_limited(c, stdin, timeout, timed_out, &Limits::default())
}

/// Bounds for `run_limited`. Output past a cap is still drained (the child never blocks) but dropped.
pub(crate) struct Limits<'a> {
    /// keeps the FIRST `max_out` bytes of stdout
    pub max_out: usize,
    /// keeps the LAST `max_err` bytes of stderr (the tail holds the error)
    pub max_err: usize,
    /// once true the child is killed and the result is `Err("cancelled")`
    pub kill: Option<&'a std::sync::atomic::AtomicBool>,
}

impl Default for Limits<'_> {
    fn default() -> Self {
        Limits { max_out: usize::MAX, max_err: usize::MAX, kill: None }
    }
}

/// `run_captured` with capped output and a kill flag polled every 5 ms.
pub(crate) fn run_limited(
    mut c: Command,
    stdin: Option<&[u8]>,
    timeout: Duration,
    timed_out: &str,
    lim: &Limits,
) -> Result<(ExitStatus, Vec<u8>, Vec<u8>), String> {
    let program = c.get_program().to_string_lossy().into_owned();
    let mut child = c
        .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn_tied()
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
        let drain = |p: Option<Box<dyn Read + Send>>, cap: usize, keep_tail: bool| {
            p.map(|mut p| {
                s.spawn(move || {
                    let (mut buf, mut chunk) = (Vec::new(), [0u8; 16384]);
                    while let Ok(n @ 1..) = p.read(&mut chunk) {
                        if keep_tail {
                            buf.extend_from_slice(&chunk[..n]);
                            if buf.len() > cap.saturating_mul(2).max(cap.saturating_add(16384)) {
                                buf.drain(..buf.len() - cap);
                            }
                        } else if buf.len() < cap {
                            buf.extend_from_slice(&chunk[..n.min(cap - buf.len())]);
                        }
                    }
                    if keep_tail && buf.len() > cap {
                        buf.drain(..buf.len() - cap);
                    }
                    buf
                })
            })
        };
        let out_t = drain(stdout.map(|p| Box::new(p) as Box<dyn Read + Send>), lim.max_out, false);
        let err_t = drain(stderr.map(|p| Box::new(p) as Box<dyn Read + Send>), lim.max_err, true);
        let deadline = Instant::now() + timeout;
        let status = loop {
            match child.try_wait() {
                Ok(Some(st)) => break Ok(st),
                Ok(None) if Instant::now() < deadline && !lim.kill.is_some_and(|k| k.load(std::sync::atomic::Ordering::SeqCst)) => {
                    std::thread::sleep(Duration::from_millis(5))
                }
                other => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err(match other {
                        Err(e) => format!("{program} wait failed: {e}"),
                        _ if lim.kill.is_some_and(|k| k.load(std::sync::atomic::Ordering::SeqCst)) => "cancelled".to_string(),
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

/// Test support: the class a child started with no priority flag gets from this process. Windows passes IDLE and
/// BELOW_NORMAL on to children, and CI runners start the test process below normal, so raise it first (best effort)
/// and expect what is really inherited.
#[cfg(all(test, windows))]
pub(crate) fn default_child_priority() -> u32 {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut std::ffi::c_void;
        fn GetPriorityClass(process: *mut std::ffi::c_void) -> u32;
        fn SetPriorityClass(process: *mut std::ffi::c_void, class: u32) -> i32;
    }
    const IDLE: u32 = 0x40;
    const NORMAL: u32 = 0x20;
    // SAFETY: the pseudo handle of this process; both calls only read or set its priority class.
    let own = unsafe {
        SetPriorityClass(GetCurrentProcess(), NORMAL);
        GetPriorityClass(GetCurrentProcess())
    };
    if own == IDLE || own == BELOW_NORMAL_PRIORITY_CLASS { own } else { NORMAL }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Priority class of a child we started (kernel32; no window, our own handle only).
    #[cfg(windows)]
    fn priority_class_of(child: &std::process::Child) -> u32 {
        use std::os::windows::io::AsRawHandle;
        #[link(name = "kernel32")]
        extern "system" {
            fn GetPriorityClass(process: *mut std::ffi::c_void) -> u32;
        }
        unsafe { GetPriorityClass(child.as_raw_handle()) }
    }

    /// Spawns `c` (a 20 s ping, stopped again at once), reports its priority class and kills it.
    #[cfg(windows)]
    fn priority_of_sleeper(mut c: Command) -> u32 {
        c.args(["-n", "20", "127.0.0.1"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        let mut child = c.spawn().unwrap_or_else(|e| panic!("cannot start ping: {e}"));
        let class = priority_class_of(&child);
        let _ = child.kill();
        let _ = child.wait();
        class
    }

    #[cfg(windows)]
    #[test]
    fn flag_constants() {
        assert_eq!(BELOW_NORMAL_PRIORITY_CLASS, 0x0000_4000);
        assert_eq!(NO_WINDOW_FLAGS, 0x0800_0000);
        assert_eq!(EXPORT_FLAGS, 0x0800_4000, "export children: no window plus below normal");
        assert_eq!(NO_WINDOW_FLAGS & BELOW_NORMAL_PRIORITY_CLASS, 0, "the default flags carry no priority");
    }

    #[cfg(windows)]
    #[test]
    fn below_normal_priority_only_for_export_children() {
        let default = default_child_priority();
        assert_eq!(priority_of_sleeper(command("ping")), default, "a plain child must keep the default priority");
        assert_eq!(priority_of_sleeper(export_command("ping")), BELOW_NORMAL_PRIORITY_CLASS, "an export child runs below normal");
    }

    /// Source level (a process handle would need ffprobe/whisper/curl running): the whisper child is lowered like the
    /// export, while the model download (curl) and the probe keep the default flags.
    #[test]
    fn only_the_whisper_child_is_lowered_curl_and_probe_keep_the_default_flags() {
        let code_of = |src: &'static str| src.split("#[cfg(test)]").next().unwrap_or_default();
        let subs = code_of(include_str!("subtitles.rs"));
        assert!(subs.contains("= export_command(\"ffmpeg\")"), "the whisper child must run below normal");
        assert!(subs.contains("= command(&crate::update::source::default_curl()"), "the model download keeps the default flags");
        assert_eq!(subs.matches("export_command(").count(), 1, "only the whisper child is lowered");
        let probe = code_of(include_str!("probe.rs"));
        assert!(probe.contains("command(\""), "probe.rs no longer builds its child with `command`");
        assert!(!probe.contains("export_command") && !probe.contains("BELOW_NORMAL") && !probe.contains("EXPORT_FLAGS"), "the probe lowered its child's priority");
    }

    /// Linux: the export child runs at nice 10 or more (field 19 of /proc/<pid>/stat, counted after the `)` of the name).
    #[cfg(target_os = "linux")]
    #[test]
    fn export_child_is_niced() {
        let o = export_command("sh")
            .args(["-c", "read -r l < /proc/self/stat; echo \"$l\""])
            .output()
            .unwrap_or_else(|e| panic!("cannot start sh: {e}"));
        let text = String::from_utf8_lossy(&o.stdout).into_owned();
        let nice: i32 = text.rsplit_once(')').and_then(|(_, rest)| rest.split_whitespace().nth(16)).and_then(|v| v.parse().ok()).unwrap_or(-99);
        assert!(nice >= 10, "export child nice is {nice}: {text:?}");
    }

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

    #[cfg(windows)]
    fn stderr_child(n: usize) -> Command {
        let mut c = command("cmd");
        c.args(["/c", &format!("for /l %i in (1,1,{n}) do @echo line%i 1>&2")]);
        c
    }

    #[cfg(windows)]
    #[test]
    fn default_limits_return_the_childs_stderr() {
        let (_, _, err) = run_captured(stderr_child(3), None, Duration::from_secs(20), "t").unwrap();
        assert!(String::from_utf8_lossy(&err).contains("line3"), "stderr lost: {err:?}");
    }

    #[cfg(windows)]
    #[test]
    fn small_max_err_keeps_the_tail() {
        let lim = Limits { max_err: 20, ..Limits::default() };
        let (_, _, err) = run_limited(stderr_child(5000), None, Duration::from_secs(60), "t", &lim).unwrap();
        let s = String::from_utf8_lossy(&err).into_owned();
        assert!(err.len() <= 20 && s.contains("5000"), "tail not kept: {s:?}");
    }
}
