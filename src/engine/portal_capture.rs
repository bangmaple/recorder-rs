//! Wayland screen recording: the portal picks the screen, PipeWire delivers frames, the pacer turns them into a constant
//! frame rate and a writer thread feeds them to ffmpeg on fd 3. `portal_source` hides all of that behind one call.
use super::ffmpeg::{self, FfmpegRecorder};
use super::{Recorder, SourceKindSetting, Warning};
use crate::capture::pacer::{Frame, Pacer, PixFmt};
use crate::engine::ffmpeg_args::Encoder;
use crate::platform::linux::portal::{self, Acquired, AshpdClient, PortalClient, PortalError, ScreenSession, SourceKind};
use crate::platform::linux::pw_stream::{FrameEvent, PwFrames};
use crate::settings::Settings;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub const PORTAL_CANCELLED: &str = "Screen selection was cancelled; nothing was recorded"; // tr
pub const PORTAL_TOKEN_STALE: &str = "The saved screen permission expired; the screen was chosen again"; // tr
pub const PORTAL_STREAM_ENDED: &str = "Screen sharing was stopped by the system; the recording up to that point was saved"; // tr
pub const PORTAL_UNAVAILABLE: &str = "No screen sharing service found. Install xdg-desktop-portal and the portal for your desktop"; // tr

/// How long the first stream size may take to arrive after the stream opened.
const FIRST_SIZE_WAIT: Duration = Duration::from_secs(5);

/// Where frames come from: PipeWire in production, a fake in tests.
pub trait FrameSource: Send {
    fn recv(&self, timeout: Duration) -> FrameEvent;
}

impl FrameSource for PwFrames {
    fn recv(&self, timeout: Duration) -> FrameEvent {
        PwFrames::recv(self, timeout)
    }
}

/// A granted screen: the open frame stream and what is needed to keep it alive and to size the video.
pub struct PortalCapture {
    pub frames: Box<dyn FrameSource>,
    /// Even width and height of the first frame; every later frame is fitted into it.
    pub size: (u32, u32),
    /// A frame that arrived while waiting for the size (not lost).
    pub first: Option<Frame>,
    /// The saved permission was refused and the picker came back.
    pub token_rejected: bool,
    /// Closing the portal session ends the stream: held until the recording is over.
    pub keepalive: Box<dyn Send>,
}

/// The picture as it must enter the video: exactly `first` in size. A frame of the same size passes through untouched; one
/// that is a pixel bigger (odd source, even video) is cropped; a smaller one sits centred 1:1; a larger one is shrunk
/// (nearest neighbour) to fit, keeping its aspect. The rest is opaque black.
pub fn fit(frame: Frame, first: (u32, u32)) -> Frame {
    let (fw, fh) = (first.0 as usize, first.1 as usize);
    let (w, h) = (frame.w as usize, frame.h as usize);
    if (w, h) == (fw, fh) || w == 0 || h == 0 {
        return frame;
    }
    let (nw, nh) = if w <= fw + 1 && h <= fh + 1 {
        (w.min(fw), h.min(fh))
    } else if w <= fw && h <= fh {
        (w, h)
    } else if fw * h <= fh * w {
        (fw, (h * fw / w).max(1))
    } else {
        ((w * fh / h).max(1), fh)
    };
    let (ox, oy) = ((fw - nw) / 2, (fh - nh) / 2);
    let mut data = Vec::with_capacity(fw * fh * 4);
    for _ in 0..fw * fh {
        data.extend_from_slice(&[0, 0, 0, 255]);
    }
    for y in 0..nh {
        let sy = y * h / nh;
        for x in 0..nw {
            let sx = x * w / nw;
            let s = sy * frame.stride + sx * 4;
            if let Some(px) = frame.data.get(s..s + 4) {
                let d = ((oy + y) * fw + ox + x) * 4;
                data[d..d + 4].copy_from_slice(px);
            }
        }
    }
    Frame { w: first.0, h: first.1, stride: fw * 4, format: frame.format, data }
}

fn even(v: u32) -> u32 {
    (v & !1).max(2)
}

/// The stream size and, when a picture arrived first, that picture. Falls back to the portal's size after a while.
fn first_size(frames: &dyn FrameSource, fallback: (u32, u32)) -> Result<((u32, u32), Option<Frame>), String> {
    let deadline = Instant::now() + FIRST_SIZE_WAIT;
    while Instant::now() < deadline {
        match frames.recv(Duration::from_millis(200)) {
            FrameEvent::FormatChanged { w, h } => return Ok(((w, h), None)),
            FrameEvent::Frame(f) => return Ok(((f.w, f.h), Some(f))),
            FrameEvent::Ended => return Err(crate::i18n::tr(PORTAL_STREAM_ENDED).into_owned()),
            FrameEvent::Timeout => {}
        }
    }
    Ok((fallback, None))
}

/// One screen request through `client` (picker or saved permission) and the frame stream `open` makes of it.
pub fn open_capture(
    client: &mut dyn PortalClient,
    dir: &Path,
    kind: SourceKind,
    open: &dyn Fn(ScreenSession) -> Result<Box<dyn FrameSource>, String>,
) -> Result<PortalCapture, String> {
    use crate::i18n::tr;
    let (session, token_rejected) = match portal::acquire_screen(client, dir, kind) {
        Acquired::Session { session, token_rejected } => (session, token_rejected),
        Acquired::Cancelled => return Err(tr(PORTAL_CANCELLED).into_owned()),
        Acquired::Failed(PortalError::Unavailable(d)) => return Err(format!("{}: {d}", tr(PORTAL_UNAVAILABLE))),
        Acquired::Failed(e) => return Err(e.to_string()),
    };
    let fallback = session.size;
    let frames = open(session)?;
    let ((w, h), first) = first_size(&*frames, fallback)?;
    Ok(PortalCapture { frames, size: (even(w), even(h)), first, token_rejected, keepalive: Box::new(()) })
}

impl From<SourceKindSetting> for SourceKind {
    fn from(k: SourceKindSetting) -> Self {
        match k {
            SourceKindSetting::Monitor => SourceKind::Monitor,
            SourceKindSetting::Window => SourceKind::Window,
        }
    }
}

/// Asks the portal for a screen (the picker shows unless a saved permission still works) and opens its PipeWire stream.
/// Blocks until the user answers: call it off the UI thread.
pub fn portal_source(kind: SourceKindSetting) -> Result<PortalCapture, String> {
    let dir = crate::platform::paths::state_dir().ok_or_else(|| crate::i18n::tr(crate::platform::paths::NO_STATE_DIR).into_owned())?;
    let mut client = AshpdClient::new();
    let mut cap = open_capture(&mut client, &dir, kind.into(), &|s| PwFrames::open(s.fd, s.node_id).map(|f| Box::new(f) as Box<dyn FrameSource>))?;
    crate::platform::note_stream_size(cap.size);
    cap.keepalive = Box::new(client);
    Ok(cap)
}

/// Pre-authorises the screen: shows the picker, saves the permission and lets go of the stream again.
pub fn authorize(kind: SourceKindSetting) -> Result<(), String> {
    portal_source(kind).map(drop)
}

pub struct PortalRecorder {
    inner: Option<FfmpegRecorder>,
    stop: Arc<AtomicBool>,
    ended: Arc<AtomicBool>,
    pump: Option<JoinHandle<()>>,
    warning: Warning,
    keepalive: Option<Box<dyn Send>>,
}

/// Frames in, constant-rate raw video out, until `stop`, the end of the stream or a write error (ffmpeg gone). Dropping
/// `out` on return ends ffmpeg's video input.
fn pump(frames: Box<dyn FrameSource>, first: Option<Frame>, size: (u32, u32), fps: u32, mut out: impl Write, stop: &AtomicBool, ended: &AtomicBool) {
    let mut pacer = Pacer::new(fps, Instant::now());
    let mut pending = first;
    while !stop.load(SeqCst) {
        let emits = match pending.take() {
            Some(f) => pacer.on_frame(Instant::now(), fit(f, size)),
            None => {
                let wait = pacer.next_tick().saturating_duration_since(Instant::now()).max(Duration::from_millis(1));
                match frames.recv(wait) {
                    FrameEvent::Frame(f) => pacer.on_frame(Instant::now(), fit(f, size)),
                    FrameEvent::FormatChanged { .. } => continue,
                    FrameEvent::Timeout => pacer.on_tick(Instant::now()),
                    FrameEvent::Ended => {
                        ended.store(true, SeqCst);
                        for e in pacer.on_tick(Instant::now()) {
                            let _ = e.0.write_tight(&mut out);
                        }
                        return;
                    }
                }
            }
        };
        for e in emits {
            if e.0.write_tight(&mut out).is_err() {
                return;
            }
        }
    }
}

/// `ffmpeg::start_with_pipe` for a granted screen: the writer thread owns the pipe and the frame stream.
pub fn start_with(program: &str, enc: Encoder, s: &Settings, out: &Path, cap: PortalCapture) -> Result<PortalRecorder, String> {
    let video_in = super::video_input::pipe::args(cap.size.0, cap.size.1, PixFmt::Bgra, s.fps);
    let (mut rec, writer) = ffmpeg::start_with_pipe(program, enc, s, out, video_in)?;
    if cap.token_rejected {
        rec.add_note(Some(&crate::i18n::tr(PORTAL_TOKEN_STALE)));
    }
    let (stop, ended) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
    let (st, en, fps) = (stop.clone(), ended.clone(), s.fps);
    let PortalCapture { frames, size, first, keepalive, .. } = cap;
    let pump = std::thread::Builder::new()
        .name("portal-pump".into())
        .spawn(move || pump(frames, first, size, fps, writer, &st, &en))
        .map_err(|e| format!("cannot start the frame writer: {e}"))?;
    Ok(PortalRecorder { inner: Some(rec), stop, ended, pump: Some(pump), warning: Warning::default(), keepalive: Some(keepalive) })
}

impl PortalRecorder {
    /// Appends a status note to the one-line description.
    pub fn add_note(&mut self, note: Option<&str>) {
        if let Some(r) = self.inner.as_mut() {
            r.add_note(note);
        }
    }

    fn join_pump(&mut self) {
        self.stop.store(true, SeqCst);
        if let Some(t) = self.pump.take() {
            let _ = t.join();
        }
    }
}

impl Drop for PortalRecorder {
    fn drop(&mut self) {
        self.join_pump();
    }
}

impl Recorder for PortalRecorder {
    fn stop(mut self: Box<Self>) -> Result<(), String> {
        let was_ended = self.ended.load(SeqCst);
        // the pipe closes with the pump: ffmpeg then finishes the file
        self.join_pump();
        let Some(inner) = self.inner.take() else { return Ok(()) };
        let r = Box::new(inner).stop();
        if r.is_ok() && was_ended {
            *self.warning.lock().unwrap_or_else(|e| e.into_inner()) = Some(crate::i18n::tr(PORTAL_STREAM_ENDED).into_owned());
        }
        self.keepalive = None; // the portal session ends after the file is closed
        r
    }
    fn alive(&self) -> bool {
        self.inner.as_ref().is_some_and(|r| r.alive())
    }
    fn info(&self) -> String {
        self.inner.as_ref().map(|r| r.info()).unwrap_or_default()
    }
    fn warning_slot(&self) -> Option<Warning> {
        Some(self.warning.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::linux::token_store;
    use std::collections::VecDeque;
    use std::os::fd::OwnedFd;
    use std::path::PathBuf;
    use std::sync::Mutex;

    type Reply = Result<Option<&'static str>, PortalError>;

    struct FakeClient {
        replies: VecDeque<Reply>,
        seen: Vec<Option<String>>,
    }

    impl FakeClient {
        fn new(r: Vec<Reply>) -> Self {
            Self { replies: r.into(), seen: vec![] }
        }
    }

    impl PortalClient for FakeClient {
        fn start_screen(&mut self, _w: SourceKind, token: Option<String>) -> Result<ScreenSession, PortalError> {
            self.seen.push(token);
            let new_token = self.replies.pop_front().expect("unexpected extra call")?;
            let fd: OwnedFd = std::fs::File::open("/dev/null").unwrap().into();
            Ok(ScreenSession { node_id: 5, fd, size: (64, 48), new_token: new_token.map(String::from) })
        }
    }

    /// Delivers `events` in order, then reports the stream ended.
    struct FakeFrames(Mutex<VecDeque<FrameEvent>>);

    impl FrameSource for FakeFrames {
        fn recv(&self, _t: Duration) -> FrameEvent {
            std::thread::sleep(Duration::from_millis(40)); // frames arrive over time, as on a real stream
            self.0.lock().unwrap().pop_front().unwrap_or(FrameEvent::Ended)
        }
    }

    fn frame(w: u32, h: u32, v: u8) -> Frame {
        Frame { w, h, stride: w as usize * 4, format: PixFmt::Bgrx, data: vec![v; w as usize * h as usize * 4] }
    }

    fn fake_open(events: Vec<FrameEvent>) -> impl Fn(ScreenSession) -> Result<Box<dyn FrameSource>, String> {
        let events = Mutex::new(Some(events));
        move |_| Ok(Box::new(FakeFrames(Mutex::new(events.lock().unwrap().take().unwrap().into()))) as Box<dyn FrameSource>)
    }

    fn scratch(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("rrs-l24-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        p
    }

    #[test]
    fn start_with_cancelled_picker_reports_cancel_and_creates_no_file() {
        let d = scratch("cancel");
        std::fs::create_dir_all(&d).unwrap();
        let mut c = FakeClient::new(vec![Err(PortalError::Cancelled)]);
        let r = open_capture(&mut c, &d, SourceKind::Monitor, &fake_open(vec![]));
        assert_eq!(r.err().as_deref(), Some(&*crate::i18n::tr(PORTAL_CANCELLED)));
        assert!(!d.join("out.mp4").exists(), "nothing is written before a screen is granted");
        assert_eq!(token_store::load(&d), None);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn stale_token_shows_picker_once_and_stores_new_token() {
        let d = scratch("stale");
        token_store::save(&d, "old").unwrap();
        let mut c = FakeClient::new(vec![Err(PortalError::TokenRejected), Ok(Some("fresh"))]);
        let cap = open_capture(&mut c, &d, SourceKind::Monitor, &fake_open(vec![FrameEvent::FormatChanged { w: 64, h: 48 }])).ok().unwrap();
        assert!(cap.token_rejected);
        assert_eq!(c.seen, vec![Some("old".to_string()), None], "the picker is asked for once, without the stale token");
        assert_eq!(token_store::load(&d).as_deref(), Some("fresh"));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn second_recording_reuses_saved_token() {
        let d = scratch("reuse");
        let mut c = FakeClient::new(vec![Ok(Some("t1")), Ok(None)]);
        for _ in 0..2 {
            let open = fake_open(vec![FrameEvent::FormatChanged { w: 64, h: 48 }]);
            assert!(open_capture(&mut c, &d, SourceKind::Monitor, &open).is_ok());
        }
        assert_eq!(c.seen, vec![None, Some("t1".to_string())]);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn portal_unavailable_message_when_no_portal() {
        let d = scratch("unavail");
        let mut c = FakeClient::new(vec![Err(PortalError::Unavailable("no bus".into()))]);
        let r = open_capture(&mut c, &d, SourceKind::Monitor, &fake_open(vec![]));
        let e = r.err().unwrap();
        assert!(e.starts_with(&*crate::i18n::tr(PORTAL_UNAVAILABLE)), "{e}");
    }

    #[test]
    fn size_comes_from_the_first_event_and_is_made_even() {
        let d = scratch("size");
        let mut c = FakeClient::new(vec![Ok(None)]);
        let open = fake_open(vec![FrameEvent::FormatChanged { w: 1921, h: 1081 }]);
        let cap = open_capture(&mut c, &d, SourceKind::Monitor, &open).ok().unwrap();
        assert_eq!(cap.size, (1920, 1080));
        let mut c = FakeClient::new(vec![Ok(None)]);
        let open = fake_open(vec![FrameEvent::Frame(frame(100, 60, 9))]);
        let cap = open_capture(&mut c, &d, SourceKind::Monitor, &open).ok().unwrap();
        assert_eq!((cap.size, cap.first.map(|f| f.w)), ((100, 60), Some(100)), "a frame that beat the format event is kept");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn window_resize_mid_recording_letterboxes_to_first_size() {
        let first = (8, 4);
        let same = frame(8, 4, 7);
        assert_eq!(fit(same.clone(), first), same, "same size passes through");
        // smaller: centred 1:1 on black
        let small = fit(frame(4, 2, 9), first);
        assert_eq!((small.w, small.h, small.stride, small.data.len()), (8, 4, 32, 8 * 4 * 4));
        let px = |f: &Frame, x: usize, y: usize| f.data[y * f.stride + x * 4..y * f.stride + x * 4 + 4].to_vec();
        assert_eq!(px(&small, 0, 0), vec![0, 0, 0, 255], "padding is opaque black");
        assert_eq!(px(&small, 2, 1), vec![9; 4], "picture starts at the centred offset");
        assert_eq!(px(&small, 5, 2), vec![9; 4]);
        assert_eq!(px(&small, 6, 3), vec![0, 0, 0, 255]);
        // bigger with another aspect: scaled down to fit inside, bars on the sides, never stretched
        let big = fit(frame(16, 4, 5), first);
        assert_eq!((big.w, big.h), (8, 4));
        assert_eq!(px(&big, 3, 0), vec![0, 0, 0, 255], "16x4 shrinks to 8x2: bars above and below");
        assert_eq!(px(&big, 3, 1), vec![5; 4]);
        // one pixel over (odd source, even target) is cropped, not rescaled
        let odd = fit(frame(9, 5, 3), first);
        assert_eq!((odd.w, odd.h, odd.data[0]), (8, 4, 3));
    }

    #[cfg(unix)]
    fn fake_ffmpeg(tag: &str, body: &str) -> String {
        super::ffmpeg::tests::fake_program(tag, "exit 0", body)
    }

    /// ffmpeg stand-in: copies fd 3 into the output file (the last argument) and prints the stderr gate line.
    #[cfg(unix)]
    const COPY_FD3: &str = "echo 'Stream mapping:' >&2; for a; do last=$a; done; cat <&3 > \"$last\"; exit 0";

    #[cfg(unix)]
    #[test]
    fn stream_end_finalises_a_valid_file() {
        let d = scratch("end");
        std::fs::create_dir_all(&d).unwrap();
        let out = d.join("out.mp4");
        let prog = fake_ffmpeg("l24-end", COPY_FD3);
        let events = vec![FrameEvent::Frame(frame(4, 2, 1)), FrameEvent::Frame(frame(4, 2, 2)), FrameEvent::Ended];
        let cap = PortalCapture {
            frames: Box::new(FakeFrames(Mutex::new(events.into()))),
            size: (4, 2),
            first: None,
            token_rejected: false,
            keepalive: Box::new(()),
        };
        let s = Settings { audio: crate::settings::AudioSource::None, fps: 30, ..Settings::default() };
        let rec = start_with(&prog, Encoder::Software, &s, &out, cap).unwrap();
        let slot = rec.warning_slot().unwrap();
        // the stream ended by itself: ffmpeg is told and exits without a stop
        let t = Instant::now();
        while rec.alive() && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!rec.alive(), "the end of the stream ends the recording by itself");
        Box::new(rec).stop().expect("a stream that ended is a saved recording, not an error");
        let len = std::fs::metadata(&out).unwrap().len();
        assert!(len >= 2 * 32 && len % 32 == 0, "whole frames only: {len}");
        let note = slot.lock().unwrap().take().expect("the user is told why it stopped");
        assert_eq!(note, crate::i18n::tr(PORTAL_STREAM_ENDED));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn user_stop_closes_the_pipe_and_leaves_no_end_note() {
        let d = scratch("stop");
        std::fs::create_dir_all(&d).unwrap();
        let out = d.join("out.mp4");
        let prog = fake_ffmpeg("l24-stop", COPY_FD3);
        // endless slow stream
        struct Slow;
        impl FrameSource for Slow {
            fn recv(&self, t: Duration) -> FrameEvent {
                std::thread::sleep(t.min(Duration::from_millis(5)));
                FrameEvent::Timeout
            }
        }
        let cap = PortalCapture { frames: Box::new(Slow), size: (4, 2), first: Some(frame(4, 2, 1)), token_rejected: false, keepalive: Box::new(()) };
        let s = Settings { audio: crate::settings::AudioSource::None, fps: 30, ..Settings::default() };
        let rec = start_with(&prog, Encoder::Software, &s, &out, cap).unwrap();
        let slot = rec.warning_slot().unwrap();
        std::thread::sleep(Duration::from_millis(200));
        assert!(rec.alive());
        Box::new(rec).stop().unwrap();
        assert!(std::fs::metadata(&out).unwrap().len() >= 32);
        assert!(slot.lock().unwrap().is_none());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
