//! The video input of ffmpeg for frame sources that are not an ffmpeg device (PipeWire): BGRA pictures with their times
//! (`capture::mkv`) on fd 3. `args` is a pure string builder (every OS); the fd 3 plumbing is Unix only.

/// Input argv for the stream on file descriptor 3. The probe limits make ffmpeg start on the first picture instead of
/// waiting for more (the writer holds the rest until ffmpeg has started).
pub fn args() -> Vec<String> {
    ["-probesize", "32", "-analyzeduration", "0", "-fpsprobesize", "0", "-f", "matroska", "-i", "pipe:3"].map(String::from).to_vec()
}

/// A pipe whose read end appears as fd 3 in the child. See `attach_fd3`.
#[cfg(unix)]
pub struct Fd3Pipe {
    pub writer: std::fs::File,
    read: Option<std::os::fd::OwnedFd>,
}

#[cfg(unix)]
impl Fd3Pipe {
    /// Drops our copy of the read end; call it right after the spawn so that the child is the only reader (the
    /// writer then fails with EPIPE when ffmpeg exits instead of blocking).
    pub fn close_read_end(&mut self) {
        self.read = None;
    }
}

/// Makes `cmd` start with the read end of a fresh anonymous pipe as fd 3 (`pre_exec` `dup2`) and returns the pipe.
/// Both ends are close-on-exec, so no other child inherits the write end and closing `writer` is the only way the
/// input ends. The write end is grown to 1 MiB (`F_SETPIPE_SZ`, Linux; best effort).
#[cfg(unix)]
pub fn attach_fd3(cmd: &mut std::process::Command) -> std::io::Result<Fd3Pipe> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    let mut fds = [0 as libc::c_int; 2];
    // SAFETY: `fds` is a valid two-element array; the fds returned are owned right below.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } == -1 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: both fds were just created by pipe() and are owned by nobody else.
    let (read, write) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    for fd in [&read, &write] {
        set_cloexec(fd.as_raw_fd())?;
    }
    #[cfg(target_os = "linux")]
    // SAFETY: plain fcntl on an fd we own; a refusal (pipe-max-size lower than 1 MiB) just keeps the default size.
    unsafe {
        libc::fcntl(write.as_raw_fd(), libc::F_SETPIPE_SZ, 1 << 20);
    }
    let rfd = read.as_raw_fd();
    // SAFETY: the closure runs between fork and exec and calls only async-signal-safe functions (dup2, fcntl). `rfd`
    // stays open in the parent until `close_read_end`, which the caller runs after the spawn returned.
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(move || {
            if rfd == 3 {
                // dup2(3, 3) is a no-op and would leave close-on-exec set: clear it by hand
                if libc::fcntl(3, libc::F_SETFD, 0) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
            } else if libc::dup2(rfd, 3) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok(Fd3Pipe { writer: std::fs::File::from(write), read: Some(read) })
}

#[cfg(unix)]
fn set_cloexec(fd: libc::c_int) -> std::io::Result<()> {
    // SAFETY: plain fcntl calls on an fd the caller owns
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        if flags == -1 || libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) == -1 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn joined(a: Vec<String>) -> String {
        a.join(" ")
    }

    #[test]
    fn pipe_args_read_a_timed_stream_without_waiting_for_more() {
        assert_eq!(joined(args()), "-probesize 32 -analyzeduration 0 -fpsprobesize 0 -f matroska -i pipe:3");
    }

    #[cfg(unix)]
    mod fd3 {
        use super::super::*;
        use crate::platform::process::SpawnTied;
        use std::io::{Read, Write};
        use std::process::{Command, Stdio};

        /// The command runs on the spawner thread (and the caller is a thread that exits at once): the dup2 closure must
        /// survive the hand-over.
        #[test]
        fn fd3_reaches_a_child_spawned_through_spawn_tied() {
            let (mut child, mut pipe) = std::thread::spawn(|| {
                let mut c = Command::new("sh");
                c.args(["-c", "cat <&3"]).stdin(Stdio::null()).stdout(Stdio::piped());
                let pipe = attach_fd3(&mut c).unwrap();
                (c.spawn_tied().unwrap(), pipe)
            })
            .join()
            .unwrap();
            pipe.close_read_end();
            pipe.writer.write_all(b"hello fd3").unwrap();
            drop(pipe); // closing the write end must end the child's input
            let mut got = String::new();
            child.stdout.take().unwrap().read_to_string(&mut got).unwrap();
            assert_eq!(got, "hello fd3");
            assert!(child.wait().unwrap().success());
        }

        /// Two pictures one second apart through fd 3 make a one second constant-rate file with the right colours. Skipped without ffmpeg/ffprobe. The codec is
        /// mpeg4 (built into every ffmpeg; this host has no libx264).
        #[test]
        fn raw_pipe_encodes_testsrc_frames() {
            use crate::capture::pacer::{Frame, PixFmt};
            let have = |p: &str| Command::new(p).arg("-version").stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success());
            if !have("ffmpeg") || !have("ffprobe") {
                eprintln!("skipped: ffmpeg/ffprobe not on PATH");
                return;
            }
            let dir = std::env::temp_dir().join(format!("rs-rawpipe-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let out = dir.join("out.mp4");
            let mut c = Command::new("ffmpeg");
            c.args(["-hide_banner", "-loglevel", "error", "-y"])
                .args(args())
                .args(["-fps_mode", "cfr", "-r", "60", "-c:v", "mpeg4", "-pix_fmt", "yuv420p", "-f", "mp4"])
                .arg(&out)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped());
            let mut pipe = attach_fd3(&mut c).unwrap();
            let mut child = c.spawn_tied().unwrap();
            pipe.close_read_end();
            let mut err = child.stderr.take().unwrap();
            let errs = std::thread::spawn(move || {
                let mut s = String::new();
                let _ = err.read_to_string(&mut s);
                s
            });
            use std::io::Write as _;
            pipe.writer.write_all(&crate::capture::mkv::header(64, 64, 60)).unwrap();
            // red in BGRA
            let f = Frame { w: 64, h: 64, stride: 256, format: PixFmt::Bgrx, data: [0, 0, 255, 255].repeat(64 * 64) };
            for ms in [0, 500, 950, 966, 983] {
                crate::capture::mkv::write_frame(&mut pipe.writer, &f, ms).unwrap();
            }
            drop(pipe);
            let status = child.wait().unwrap();
            let stderr = errs.join().unwrap();
            assert!(status.success(), "ffmpeg failed: {stderr}");
            let probe = Command::new("ffprobe")
                .args(["-v", "error", "-show_entries", "format=duration", "-of", "default=nw=1:nk=1"])
                .arg(&out)
                .output()
                .unwrap();
            let dur: f64 = String::from_utf8_lossy(&probe.stdout).trim().parse().unwrap();
            let rgb = Command::new("ffmpeg").args(["-v", "error", "-i"]).arg(&out).args(["-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "rgb24", "-"]).output().unwrap().stdout;
            assert!(rgb[0] > 200 && rgb[1] < 60 && rgb[2] < 60, "colour order: {:?}", &rgb[..3]);
            let _ = std::fs::remove_dir_all(&dir);
            assert!((dur - 1.0).abs() <= 0.1, "duration {dur}");
        }

        #[cfg(target_os = "linux")]
        #[test]
        fn write_end_is_a_megabyte_pipe() {
            use std::os::fd::AsRawFd;
            let mut c = Command::new("true");
            let pipe = attach_fd3(&mut c).unwrap();
            // SAFETY: plain fcntl query on an fd we own
            let sz = unsafe { libc::fcntl(pipe.writer.as_raw_fd(), libc::F_GETPIPE_SZ) };
            // Control: an unprivileged process over `pipe-user-pages-soft` (many pipes open on the machine) is refused any
            // size above one page; then the request is best effort by design and this test cannot see it.
            let mut fds = [0; 2];
            // SAFETY: fds is a two-element array; both ends are closed again below
            let refused = unsafe {
                libc::pipe(fds.as_mut_ptr());
                let r = libc::fcntl(fds[1], libc::F_SETPIPE_SZ, 1 << 20) == -1;
                libc::close(fds[0]);
                libc::close(fds[1]);
                r
            };
            if refused {
                eprintln!("skipped: the kernel refuses a 1 MiB pipe to this user right now");
                return;
            }
            assert!(sz >= 1 << 20, "pipe size {sz}");
        }

        #[test]
        fn the_write_end_is_not_inherited_by_other_children() {
            let mut c = Command::new("true");
            let pipe = attach_fd3(&mut c).unwrap();
            // an unrelated child started afterwards sees no extra fd: ls /proc/self/fd lists 0,1,2 and its own dir fd
            let out = Command::new("sh").args(["-c", "ls /proc/self/fd | wc -l"]).output().unwrap();
            let n: usize = String::from_utf8_lossy(&out.stdout).trim().parse().unwrap();
            let _keep = &pipe;
            assert!(n <= 5, "child inherited {n} fds");
        }
    }
}
