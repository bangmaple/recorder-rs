//! The video input of ffmpeg for frame sources that are not an ffmpeg device (PipeWire): BGRA pictures with their times
//! (`capture::mkv`) on fd 3 (a named pipe on Windows). `args` is a pure string builder (every OS).

/// Input argv for the stream on file descriptor 3. The probe limits make ffmpeg start on the first picture instead of
/// waiting for more (the writer holds the rest until ffmpeg has started).
pub fn args() -> Vec<String> {
    ["-probesize", "32", "-analyzeduration", "0", "-fpsprobesize", "0", "-f", "matroska", "-i", FD3].map(String::from).to_vec()
}

/// The input url in `args`. Windows has no fd 3: `ffmpeg::start_with_pipe` puts its named pipe there.
pub const FD3: &str = "pipe:3";

/// The writing end of the video input.
#[cfg(unix)]
pub type VideoWriter = std::fs::File;
#[cfg(windows)]
pub type VideoWriter = NamedPipeWriter;

#[cfg(windows)]
pub use feed::NamedPipeWriter;
#[cfg(windows)]
mod feed {
    use std::io::{Error, ErrorKind, Write};
    use std::os::windows::io::{AsRawHandle, FromRawHandle, IntoRawHandle};
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    use std::time::{Duration, Instant};
    use windows::Win32::Foundation::{ERROR_PIPE_CONNECTED, ERROR_PIPE_LISTENING, HANDLE};
    use windows::Win32::System::Pipes::{ConnectNamedPipe, SetNamedPipeHandleState, PIPE_READMODE_BYTE, PIPE_WAIT};

    /// How long ffmpeg may take to open its video input.
    const CONNECT_WAIT: Duration = Duration::from_secs(15);

    /// A one-reader named pipe only the current user can open. The first write waits for ffmpeg; closing it ends the
    /// video input.
    pub struct NamedPipeWriter {
        pipe: std::fs::File,
        connected: bool,
        alive: Box<dyn FnMut() -> bool + Send>,
    }

    impl NamedPipeWriter {
        /// The writer and the path ffmpeg opens. `alive` ends the wait for a reader that will never come.
        pub fn create(alive: Box<dyn FnMut() -> bool + Send>) -> Result<(NamedPipeWriter, String), String> {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let name = format!(r"\\.\pipe\{}-video-{}-{}", crate::platform::paths::app_name(), std::process::id(), NEXT.fetch_add(1, SeqCst));
            let h = crate::control::create_feed_pipe(&name)?;
            // SAFETY: a fresh handle this `File` now owns
            let pipe = unsafe { std::fs::File::from_raw_handle(h.into_raw_handle()) };
            Ok((NamedPipeWriter { pipe, connected: false, alive }, name))
        }

        fn connect(&mut self) -> std::io::Result<()> {
            let h = HANDLE(self.pipe.as_raw_handle() as _);
            let until = Instant::now() + CONNECT_WAIT;
            loop {
                // non-blocking mode: success means "listening", a connected reader shows as ERROR_PIPE_CONNECTED
                match unsafe { ConnectNamedPipe(h, None) } {
                    Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult() => break,
                    Err(e) if e.code() != ERROR_PIPE_LISTENING.to_hresult() => return Err(e.into()),
                    _ => {}
                }
                if !(self.alive)() || Instant::now() >= until {
                    return Err(Error::new(ErrorKind::BrokenPipe, "ffmpeg did not open the video pipe"));
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            let mode = PIPE_READMODE_BYTE | PIPE_WAIT;
            unsafe { SetNamedPipeHandleState(h, Some(&mode), None, None) }?;
            self.connected = true;
            Ok(())
        }
    }

    impl Write for NamedPipeWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if !self.connected {
                self.connect()?;
            }
            self.pipe.write(buf)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(()) // nothing is held here; `FlushFileBuffers` would wait for the reader
        }
    }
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

        /// The recording argv with piped sound and an encoder that holds frames back (x264) must keep every second. Both
        /// pipes are fed in real time (only then does the stall show: without the `-shortest` bound this file is 0.2 s).
        /// Skipped without ffmpeg/ffprobe/libx264.
        #[test]
        fn software_recording_with_piped_sound_keeps_its_length() {
            use crate::capture::pacer::{Frame, PixFmt};
            use crate::engine::ffmpeg_args::{build_args_piped, Encoder};
            use crate::settings::{Codec, Settings};
            use std::io::{BufRead, BufReader};
            use std::time::{Duration, Instant};
            let lists = Command::new("ffmpeg").args(["-hide_banner", "-encoders"]).output().is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("libx264"));
            if !lists || Command::new("ffprobe").arg("-version").output().is_err() {
                eprintln!("skipped: ffmpeg with libx264 and ffprobe not on PATH");
                return;
            }
            let out = std::env::temp_dir().join(format!("rs-shortest-{}.mp4", std::process::id()));
            let s = Settings { codec: Codec::H264, fps: 30, ..Settings::default() };
            let mut c = Command::new("ffmpeg");
            c.arg("-hide_banner").args(build_args_piped(&s, Encoder::Software, true, &out, args()).unwrap()).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped());
            let mut pipe = attach_fd3(&mut c).unwrap();
            let mut child = c.spawn_tied().unwrap();
            pipe.close_read_end();
            let err = child.stderr.take().unwrap();
            let (started, start) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                for line in BufReader::new(err).split(b'\n').map_while(Result::ok) {
                    if line.starts_with(b"Stream mapping:") {
                        let _ = started.send(());
                    }
                }
            });
            let f = Frame { w: 640, h: 360, stride: 2560, format: PixFmt::Bgra, data: vec![90; 640 * 360 * 4] };
            pipe.writer.write_all(&crate::capture::mkv::header(640, 360, 30)).unwrap();
            crate::capture::mkv::write_frame(&mut pipe.writer, &f, 0).unwrap();
            start.recv_timeout(Duration::from_secs(10)).expect("ffmpeg started");
            let zero = Instant::now();
            let mut sound = child.stdin.take().unwrap();
            // the app's stop: whatever was not yet taken is not written afterwards
            let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let st = stop.clone();
            let audio = std::thread::spawn(move || {
                for i in 1u32.. {
                    if st.load(std::sync::atomic::Ordering::SeqCst) || sound.write_all(&[0u8; 960 * 4]).is_err() {
                        break;
                    }
                    std::thread::sleep((Duration::from_millis(10) * i).saturating_sub(zero.elapsed()));
                }
                sound
            });
            for i in 1..=180u32 {
                std::thread::sleep((Duration::from_secs(1) * i / 30).saturating_sub(zero.elapsed()));
                crate::capture::mkv::write_frame(&mut pipe.writer, &f, zero.elapsed().as_millis() as u64).unwrap();
            }
            stop.store(true, std::sync::atomic::Ordering::SeqCst);
            drop(pipe);
            drop(audio.join().unwrap());
            assert!(child.wait().unwrap().success());
            let probe = Command::new("ffprobe").args(["-v", "error", "-select_streams", "v:0", "-show_entries", "stream=duration", "-of", "default=nw=1:nk=1"]).arg(&out).output().unwrap();
            let secs: f64 = String::from_utf8_lossy(&probe.stdout).trim().parse().unwrap();
            let _ = std::fs::remove_file(&out);
            assert!(secs >= 5.0, "6 s recorded, {secs} s in the file");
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
