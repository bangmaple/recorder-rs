//! The video input of ffmpeg for frame sources that are not an ffmpeg device (PipeWire): BGRA pictures with their times
//! (`capture::mkv`) on fd 3 (a named pipe on Windows). `args` is a pure string builder (every OS).

use std::time::{Duration, Instant};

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
    use std::collections::HashMap;
    use std::io::{Error, ErrorKind, Write};
    use std::os::windows::io::{AsRawHandle, FromRawHandle, IntoRawHandle};
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    use std::sync::Arc;
    use std::time::Duration;
    use windows::Win32::Foundation::{ERROR_PIPE_CONNECTED, ERROR_PIPE_LISTENING, HANDLE};
    use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
    use windows::Win32::System::Pipes::{ConnectNamedPipe, GetNamedPipeClientProcessId, SetNamedPipeHandleState, PIPE_READMODE_BYTE, PIPE_WAIT};

    /// How long ffmpeg may take to open its video input.
    const CONNECT_WAIT: Duration = Duration::from_secs(15);

    /// Every running process's parent.
    fn parents() -> HashMap<u32, u32> {
        let mut map = HashMap::new();
        // SAFETY: the snapshot handle is owned and closed below; `e` is sized as the calls expect
        unsafe {
            let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return map };
            let snap = windows::core::Owned::new(snap);
            let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
            let mut more = Process32FirstW(*snap, &mut e).is_ok();
            while more {
                map.insert(e.th32ProcessID, e.th32ParentProcessID);
                more = Process32NextW(*snap, &mut e).is_ok();
            }
        }
        map
    }

    /// A one-reader named pipe only the current user can open, and only ffmpeg (or what our ffmpeg started) is served.
    /// The first write waits for it; closing the pipe ends the video input.
    pub struct NamedPipeWriter {
        pipe: std::fs::File,
        connected: bool,
        /// The id of our ffmpeg while it runs.
        child: Box<dyn FnMut() -> Option<u32> + Send>,
        stop: Option<Arc<AtomicBool>>,
    }

    impl NamedPipeWriter {
        /// The writer and the path ffmpeg opens.
        pub fn create(child: Box<dyn FnMut() -> Option<u32> + Send>) -> Result<(NamedPipeWriter, String), String> {
            // random, so another account cannot take the name before we do
            let mut id = [0u8; 16];
            crate::control::wire::fill_random(&mut id)?;
            let name = format!(r"\\.\pipe\{}-video-{:032x}", crate::platform::paths::app_name(), u128::from_le_bytes(id));
            let h = crate::control::create_feed_pipe(&name)?;
            // SAFETY: a fresh handle this `File` now owns
            let pipe = unsafe { std::fs::File::from_raw_handle(h.into_raw_handle()) };
            Ok((NamedPipeWriter { pipe, connected: false, child, stop: None }, name))
        }

        /// Setting `stop` ends a wait for a reader that has not come yet.
        pub fn stop_on(&mut self, stop: Arc<AtomicBool>) {
            self.stop = Some(stop);
        }

        fn connect(&mut self) -> std::io::Result<()> {
            let h = HANDLE(self.pipe.as_raw_handle() as _);
            let (child, stop) = (&mut self.child, &self.stop);
            super::wait_for_reader(
                // non-blocking mode: success means "listening", a connected reader shows as ERROR_PIPE_CONNECTED
                &mut || match unsafe { ConnectNamedPipe(h, None) } {
                    Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult() => Ok(true),
                    Err(e) if e.code() != ERROR_PIPE_LISTENING.to_hresult() => Err(e.into()),
                    _ => Ok(false),
                },
                &mut || stop.as_ref().is_some_and(|s| s.load(SeqCst)) || child().is_none(),
                CONNECT_WAIT,
            )?;
            let mut reader = 0;
            unsafe { GetNamedPipeClientProcessId(h, &mut reader) }?;
            let map = parents();
            if !child().is_some_and(|c| super::descends_from(reader, c, &|p| map.get(&p).copied())) {
                return Err(Error::new(ErrorKind::PermissionDenied, "another process opened the video pipe"));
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
            // As the app: sound starts at "Stream mapping:" or after its fallback. ffmpeg 8.0 (Ubuntu 26.04) prints that
            // line only once the first sound has arrived.
            let _ = start.recv_timeout(crate::engine::ffmpeg::AUDIO_GATE_FALLBACK);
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

        #[cfg(target_os = "linux")]
        #[test]
        fn the_write_end_is_not_inherited_by_other_children() {
            use std::os::fd::AsRawFd;
            let mut c = Command::new("true");
            let pipe = attach_fd3(&mut c).unwrap();
            // by inode, not by fd count: the test runner and parallel tests leave fds of their own open
            let ours = std::fs::read_link(format!("/proc/self/fd/{}", pipe.writer.as_raw_fd())).unwrap();
            let ours = ours.to_str().unwrap();
            // an unrelated child started afterwards does not have our pipe
            let out = Command::new("sh").args(["-c", "ls -l /proc/self/fd"]).output().unwrap();
            let fds = String::from_utf8_lossy(&out.stdout);
            assert!(fds.contains("/proc/"), "no fd list: {fds}");
            assert!(!fds.contains(ours), "child inherited {ours}: {fds}");
        }
    }
}

/// Waits until `connected` says the reader is there. `give_up` (the recording was stopped, ffmpeg is gone) and `wait`
/// end it.
#[cfg_attr(not(windows), allow(dead_code))] // the Windows feed pipe
pub(crate) fn wait_for_reader(connected: &mut dyn FnMut() -> std::io::Result<bool>, give_up: &mut dyn FnMut() -> bool, wait: Duration) -> std::io::Result<()> {
    let until = Instant::now() + wait;
    loop {
        if connected()? {
            return Ok(());
        }
        if give_up() || Instant::now() >= until {
            return Err(std::io::Error::new(std::io::ErrorKind::BrokenPipe, "ffmpeg did not open the video pipe"));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Whether process `pid` is `ancestor` or was started by it, directly or through launcher shims.
#[cfg_attr(not(windows), allow(dead_code))] // the Windows feed pipe
pub(crate) fn descends_from(pid: u32, ancestor: u32, parent: &dyn Fn(u32) -> Option<u32>) -> bool {
    // parent ids can be reused and form a loop: a few levels are more than any shim needs
    std::iter::successors(Some(pid), |p| parent(*p)).take(8).any(|p| p == ancestor)
}

#[cfg(test)]
mod reader_tests {
    use super::*;

    #[test]
    fn stop_ends_the_wait_for_a_reader() {
        let mut polls = 0;
        let e = wait_for_reader(&mut || Ok(false), &mut || { polls += 1; polls > 2 }, Duration::from_secs(60)).unwrap_err();
        assert_eq!((e.kind(), polls), (std::io::ErrorKind::BrokenPipe, 3));
        assert!(wait_for_reader(&mut || Ok(true), &mut || true, Duration::ZERO).is_ok(), "a reader that is there wins");
        assert!(wait_for_reader(&mut || Ok(false), &mut || false, Duration::ZERO).is_err());
    }

    #[test]
    fn only_our_child_or_its_children_may_read() {
        let parent = |p| match p { 30 => Some(20), 20 => Some(10), 10 => Some(1), 7 => Some(7), _ => None };
        assert!(descends_from(10, 10, &parent));
        assert!(descends_from(30, 10, &parent), "grandchild of a launcher");
        assert!(!descends_from(99, 10, &parent));
        assert!(!descends_from(1, 10, &parent));
        assert!(!descends_from(7, 10, &parent), "a loop ends");
    }
}
