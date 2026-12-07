//! Webcam capture child and frames for the bubble (T5).
//!
//! The camera runs as one windowless ffmpeg child in the kill-on-close job, only while a Screen/Area recording with
//! the webcam on runs or during the 10 s preview. Frames stay in memory: nothing is written to disk, nothing is sent.

use crate::platform::process::SpawnTied;
use crate::editor::cmd::command;
use crate::engine::ffmpeg::assign_to_kill_on_close_job;
use crate::engine::ffmpeg_args::dshow_input;
use crate::settings::{RecordMode, Settings, WebcamSize};
use std::io::Read;
use std::process::{Child, Stdio};

pub const CAMERA_IN_USE_AS_SOURCE: &str = "Camera already used as the recording source"; // tr
pub const CAMERA_UNAVAILABLE: &str = "Camera unavailable: {0}"; // tr

/// ffmpeg argv (without the program) that streams `alt` as square `px`×`px` BGRA frames at 30 fps on stdout.
pub fn webcam_args(alt: &str, px: u32) -> Result<Vec<String>, String> {
    let input = dshow_input(alt, None)?;
    let vf = format!("scale={px}:{px}:force_original_aspect_ratio=increase,crop={px}:{px},format=bgra");
    Ok(["-hide_banner", "-f", "dshow", "-i", &input, "-vf", &vf, "-r", "30", "-f", "rawvideo", "pipe:1"].map(String::from).to_vec())
}

/// Bubble side in physical px: 160/240/320 × scale, rounded down to even.
pub fn bubble_px(size: WebcamSize, scale: f32) -> u32 {
    let base = match size {
        WebcamSize::S => 160.0,
        WebcamSize::M => 240.0,
        WebcamSize::L => 320.0,
    };
    ((base * scale.max(0.0)) as u32) & !1
}

/// The webcam is also the Device-mode video source: it cannot be opened twice.
pub fn conflicts(s: &Settings) -> bool {
    s.record_mode == RecordMode::Device && s.device_video.is_some() && s.device_video == s.webcam_device
}

/// A camera child as far as stopping it goes (`Child`, or a fake in tests).
pub trait Reapable: Send + 'static {
    /// Asks the OS to end it; returns at once.
    fn kill(&mut self);
    /// True once it has exited (and been reaped).
    fn exited(&mut self) -> bool;
    /// Blocks until it has exited.
    fn wait(&mut self);
}

impl Reapable for Child {
    fn kill(&mut self) {
        let _ = Child::kill(self);
    }
    fn exited(&mut self) -> bool {
        !matches!(self.try_wait(), Ok(None))
    }
    fn wait(&mut self) {
        let _ = Child::wait(self);
    }
}

/// How long the caller waits for a killed camera to exit before a reaper thread takes over.
pub const REAP_BOUND: std::time::Duration = std::time::Duration::from_secs(2);

/// The same wait on the UI-thread stop path: the kill (LED off) is sent before the poll, so a short bound costs no
/// privacy; past it the detached reaper owns the child. Keeps stop + the 500 ms worker join well under a second.
pub const STOP_REAP_BOUND: std::time::Duration = std::time::Duration::from_millis(300);

/// Kills `c` on the caller's thread (the LED-off request is immediate), waits at most `bound` for it to exit, and if it
/// has not exited hands it to a detached reaper thread that does the final blocking wait: the caller never hangs on a
/// driver stuck in kernel I/O. Returns the reaper when one was needed. The kill-on-close job stays the backstop.
pub fn kill_and_reap<C: Reapable>(mut c: C, bound: std::time::Duration) -> Option<std::thread::JoinHandle<()>> {
    c.kill();
    let end = std::time::Instant::now() + bound;
    loop {
        if c.exited() {
            return None;
        }
        if std::time::Instant::now() >= end {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    // if the thread cannot start, the child drops here; the job still ends it with the app
    std::thread::Builder::new().name("webcam-reap".into()).spawn(move || c.wait()).ok()
}

/// A stop closure for `c`: the first call kills and reaps (bounded), later calls do nothing.
pub fn stopper<C: Reapable>(c: C, bound: std::time::Duration) -> Box<dyn FnMut() + Send> {
    let mut c = Some(c);
    Box::new(move || {
        if let Some(c) = c.take() {
            kill_and_reap(c, bound);
        }
    })
}

/// The stop closure for the overlay host's UI-thread stop path.
pub fn stop_path<C: Reapable>(c: C) -> Box<dyn FnMut() + Send> {
    stopper(c, STOP_REAP_BOUND)
}

/// Puts a new camera child into the kill-on-close job; on failure it is killed and reaped and an error returned
/// (a camera outside the job could outlive a crash of the app: never run it).
fn guard_job<C: Reapable>(c: C, assign: impl FnOnce(&C) -> bool) -> Result<C, String> {
    if assign(&c) {
        return Ok(c);
    }
    kill_and_reap(c, REAP_BOUND);
    Err("camera not started: no kill-on-close job".into())
}

/// Starts the camera child: windowless, in the kill-on-close job, frames on stdout, errors on stderr.
pub fn spawn(program: &str, alt: &str, px: u32) -> Result<Child, String> {
    let mut c = command(program);
    c.args(webcam_args(alt, px)?).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    guard_job(c.spawn_tied().map_err(|e| e.to_string())?, assign_to_kill_on_close_job)
}

/// Splits a raw BGRA stream into whole `px*px*4` frames.
pub struct FrameReader<R: Read> {
    r: R,
    len: usize,
}

impl<R: Read> FrameReader<R> {
    pub fn new(r: R, px: u32) -> Self {
        FrameReader { r, len: (px as usize) * (px as usize) * 4 }
    }

    /// The next whole frame; None at end of stream (a partial tail is dropped).
    pub fn next_frame(&mut self) -> std::io::Result<Option<Vec<u8>>> {
        let mut buf = Vec::new();
        Ok(self.read_into(&mut buf)?.then_some(buf))
    }

    /// Fills `buf` (resized to one frame) with the next whole frame, reusing its allocation; false at end of stream.
    pub fn read_into(&mut self, buf: &mut Vec<u8>) -> std::io::Result<bool> {
        buf.resize(self.len, 0);
        let mut got = 0;
        while got < self.len {
            match self.r.read(&mut buf[got..]) {
                Ok(0) => return Ok(false),
                Ok(n) => got += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bubble_px_table() {
        assert_eq!(bubble_px(WebcamSize::S, 1.0), 160);
        assert_eq!(bubble_px(WebcamSize::M, 1.0), 240);
        assert_eq!(bubble_px(WebcamSize::L, 1.0), 320);
        assert_eq!(bubble_px(WebcamSize::M, 1.25), 300);
        assert_eq!(bubble_px(WebcamSize::S, 1.33), 212, "212.8 -> 212");
        assert_eq!(bubble_px(WebcamSize::L, 1.5), 480);
        assert_eq!(bubble_px(WebcamSize::S, 1.01), 160, "161.6 -> 161 -> even 160");
    }

    #[test]
    fn webcam_args_exact() {
        let a = webcam_args("@device_pnp_cam", 240).unwrap();
        assert_eq!(
            a.join(" "),
            "-hide_banner -f dshow -i video=@device_pnp_cam -vf scale=240:240:force_original_aspect_ratio=increase,crop=240:240,format=bgra -r 30 -f rawvideo pipe:1"
        );
        for bad in ["a\"b", "a:b", "a\nb", ""] {
            assert!(webcam_args(bad, 240).is_err(), "{bad:?}");
        }
        assert!(webcam_args(&"x".repeat(600), 240).is_err());
    }

    #[test]
    fn frame_reader_reads_n_frames_then_none() {
        let px = 4;
        let n = 4 * 4 * 4;
        let mut data = Vec::new();
        for v in [1u8, 2, 3] {
            data.extend(std::iter::repeat_n(v, n));
        }
        data.extend([9u8; 10]); // partial tail
        // a reader that hands out at most 7 bytes per call
        struct Slow(std::io::Cursor<Vec<u8>>);
        impl Read for Slow {
            fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
                let k = b.len().min(7);
                self.0.read(&mut b[..k])
            }
        }
        let mut r = FrameReader::new(Slow(std::io::Cursor::new(data)), px);
        for v in [1u8, 2, 3] {
            assert_eq!(r.next_frame().unwrap(), Some(vec![v; n]));
        }
        assert_eq!(r.next_frame().unwrap(), None);
    }

    #[test]
    fn conflict_with_device_mode() {
        let s = |m, d: Option<&str>, w: Option<&str>| Settings { record_mode: m, device_video: d.map(Into::into), webcam_device: w.map(Into::into), ..Settings::default() };
        assert!(conflicts(&s(RecordMode::Device, Some("@c"), Some("@c"))));
        assert!(!conflicts(&s(RecordMode::Device, Some("@c"), Some("@d"))));
        assert!(!conflicts(&s(RecordMode::Fullscreen, Some("@c"), Some("@c"))));
        assert!(!conflicts(&s(RecordMode::Device, None, None)));
    }

    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
    use std::sync::{mpsc, Arc};
    use std::time::{Duration, Instant};

    /// A child that ignores kill until `release` fires (a driver stuck in kernel I/O); `wait` blocks up to 30 s.
    struct Stuck {
        kills: Arc<AtomicUsize>,
        done: Arc<AtomicBool>,
        release: mpsc::Receiver<()>,
        dies_on_kill: bool,
    }
    impl Reapable for Stuck {
        fn kill(&mut self) {
            self.kills.fetch_add(1, SeqCst);
            if self.dies_on_kill {
                self.done.store(true, SeqCst);
            }
        }
        fn exited(&mut self) -> bool {
            self.done.load(SeqCst)
        }
        fn wait(&mut self) {
            let _ = self.release.recv_timeout(Duration::from_secs(30));
            self.done.store(true, SeqCst);
        }
    }
    fn stuck(dies: bool) -> (Stuck, Arc<AtomicUsize>, Arc<AtomicBool>, mpsc::Sender<()>) {
        let (tx, rx) = mpsc::channel();
        let (k, d) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicBool::new(false)));
        (Stuck { kills: k.clone(), done: d.clone(), release: rx, dies_on_kill: dies }, k, d, tx)
    }

    #[test]
    fn stuck_child_never_blocks_the_caller_and_a_reaper_owns_it() {
        let (c, kills, done, release) = stuck(false);
        let t = Instant::now();
        let reaper = kill_and_reap(c, Duration::from_millis(200));
        assert!(t.elapsed() < Duration::from_secs(3), "returned in {:?}", t.elapsed());
        assert_eq!(kills.load(SeqCst), 1, "kill requested on the caller's thread");
        let reaper = reaper.expect("a reaper thread owns the child");
        assert!(!reaper.is_finished() && !done.load(SeqCst), "still waiting in the reaper");
        drop(release); // the driver lets go
        reaper.join().unwrap();
        assert!(done.load(SeqCst), "reaper reaped it");
    }

    #[test]
    fn normal_child_is_killed_and_reaped_promptly() {
        let (c, kills, done, _release) = stuck(true);
        let t = Instant::now();
        assert!(kill_and_reap(c, REAP_BOUND).is_none(), "no reaper needed");
        assert!(t.elapsed() < Duration::from_millis(500));
        assert_eq!((kills.load(SeqCst), done.load(SeqCst)), (1, true));
    }

    #[test]
    fn stop_path_on_a_stuck_child_returns_within_the_ui_budget() {
        let (c, kills, done, _release) = stuck(false);
        let mut stop = stop_path(c);
        let t = Instant::now();
        stop();
        assert!(t.elapsed() <= Duration::from_millis(450), "UI thread blocked {:?}", t.elapsed());
        assert_eq!((kills.load(SeqCst), done.load(SeqCst)), (1, false), "killed at once, reaper owns the wait");
    }

    #[test]
    fn stop_path_normal_child_is_killed_and_reaped_promptly() {
        let (c, kills, done, _release) = stuck(true);
        let t = Instant::now();
        stop_path(c)();
        assert!(t.elapsed() < Duration::from_millis(200));
        assert_eq!((kills.load(SeqCst), done.load(SeqCst)), (1, true));
    }

    #[test]
    fn double_stop_is_safe() {
        let (c, kills, _d, _r) = stuck(true);
        let mut stop = stopper(c, REAP_BOUND);
        stop();
        stop();
        assert_eq!(kills.load(SeqCst), 1);
    }

    #[test]
    fn job_assignment_failure_kills_the_camera_and_errors() {
        let (c, kills, done, _r) = stuck(true);
        let r = guard_job(c, |_| false);
        assert!(r.is_err());
        assert_eq!((kills.load(SeqCst), done.load(SeqCst)), (1, true), "camera killed");
        let (c, kills, _d, _r) = stuck(true);
        assert!(guard_job(c, |_| true).is_ok());
        assert_eq!(kills.load(SeqCst), 0, "a job-held camera is kept");
    }
}
