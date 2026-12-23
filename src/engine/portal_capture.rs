//! Wayland screen recording: the portal picks the screen, PipeWire delivers frames, the pacer samples them at the frame
//! rate and a writer thread feeds the changed ones, with their times, to ffmpeg on fd 3. `portal_source` hides all of that behind one call.
use super::ffmpeg::{self, Cuts, FfmpegRecorder};
use super::{Recorder, SourceKindSetting, Warning};
use crate::capture::mkv;
use crate::capture::pacer::{Frame, Pacer};
use crate::engine::ffmpeg_args::Encoder;
use crate::platform::linux::portal::{self, Acquired, AshpdClient, PortalClient, PortalError, ScreenSession, SourceKind};
use crate::platform::linux::pw_stream::{FrameEvent, PwFrames};
use crate::settings::Settings;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, OnceLock};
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

/// An unchanged picture is sent again this often: ffmpeg needs input to keep the file growing, and it must be less than
/// the `-shortest` buffer.
const KEEPALIVE: Duration = Duration::from_millis(200);
/// Without ffmpeg's start line the pictures are timed from here (the sound gate's fallback).
const GATE_FALLBACK: Duration = Duration::from_secs(5);

/// The writer side of the pipe: a picture goes out when it changed (or for `KEEPALIVE`), stamped with its time since
/// ffmpeg started pulling frames. The first one goes out at once, at time zero, so ffmpeg can open the input.
struct Sink<'a, W> {
    out: W,
    cuts: &'a Cuts,
    gate: &'a OnceLock<Instant>,
    start: Instant,
    fps: u32,
    /// The last picture written, its time in the stream and when it left.
    sent: Option<(Arc<Frame>, u64, Instant)>,
}

impl<W: Write> Sink<'_, W> {
    fn put(&mut self, f: &Arc<Frame>, now: Instant, last: bool) -> std::io::Result<()> {
        let ms = match &self.sent {
            None => {
                self.out.write_all(&mkv::header(f.w, f.h, self.fps))?;
                0
            }
            Some((sent, ms, at)) => {
                let Some(zero) = self.gate.get().copied().or_else(|| (now.duration_since(self.start) >= GATE_FALLBACK).then_some(self.start)) else { return Ok(()) };
                if !last && Arc::ptr_eq(sent, f) && now.duration_since(*at) < KEEPALIVE {
                    return Ok(());
                }
                let t = now.saturating_duration_since(zero).saturating_sub(self.cuts.cut_since(zero, now)).as_millis() as u64;
                if t <= *ms && !last {
                    return Ok(());
                }
                t.max(ms + 1)
            }
        };
        mkv::write_frame(&mut self.out, f, ms)?;
        self.sent = Some((f.clone(), ms, now));
        Ok(())
    }
}

/// Frames in, timed video out, until `stop`, the end of the stream or a write error (ffmpeg gone). The last picture is
/// written once more so the video lasts as long as the recording; dropping `out` on return ends ffmpeg's video input.
/// While paused nothing is written (see `Cuts`): the picture at the pause closes the span before it.
#[allow(clippy::too_many_arguments)]
fn pump(frames: Box<dyn FrameSource>, first: Option<Frame>, size: (u32, u32), fps: u32, out: impl Write, stop: &AtomicBool, ended: &AtomicBool, gate: &OnceLock<Instant>, cuts: &Cuts) {
    let mut pacer = Pacer::new(fps, Instant::now());
    let mut sink = Sink { out, cuts, gate, start: Instant::now(), fps, sent: None };
    let mut paused = false;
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
                        break;
                    }
                }
            }
        };
        // ticks that were missed (a slow write) need no pictures of their own: the times tell ffmpeg what to repeat
        let was = std::mem::replace(&mut paused, cuts.paused());
        let due = if was != paused {
            pacer.held().map(|f| (f, true)) // the picture at the pause, and the first one after it
        } else if paused {
            None
        } else {
            emits.last().map(|e| (&e.0, false))
        };
        if let Some((f, forced)) = due {
            if sink.put(f, Instant::now(), forced).is_err() {
                return;
            }
        }
    }
    // three pictures one tick apart: at end of input ffmpeg repeats the last one by the median of the recent gaps, so a
    // still screen would otherwise run up to `KEEPALIVE` past the stop
    // nothing when stopped while paused: the held picture is from the cut span
    if let Some(f) = pacer.held().filter(|_| !cuts.paused()) {
        for _ in 0..3 {
            let _ = sink.put(f, Instant::now(), true);
            std::thread::sleep(Duration::from_secs(1) / fps.max(1));
        }
    }
}

/// `ffmpeg::start_with_pipe` for a granted screen: the writer thread owns the pipe and the frame stream.
pub fn start_with(program: &str, enc: Encoder, s: &Settings, out: &Path, cap: PortalCapture) -> Result<PortalRecorder, String> {
    let video_in = super::video_input::pipe::args();
    let s = &Settings { capture_size: Some(cap.size), ..s.clone() };
    let (mut rec, writer) = ffmpeg::start_with_pipe(program, enc, s, out, video_in)?;
    if cap.token_rejected {
        rec.add_note(Some(&crate::i18n::tr(PORTAL_TOKEN_STALE)));
    }
    let (stop, ended) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
    let (st, en, fps) = (stop.clone(), ended.clone(), s.fps);
    let PortalCapture { frames, size, first, keepalive, .. } = cap;
    let (gate, cuts) = (rec.gate(), rec.cuts());
    let pump = std::thread::Builder::new()
        .name("portal-pump".into())
        .spawn(move || pump(frames, first, size, fps, writer, &st, &en, &gate, &cuts))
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

    /// The pause switch of a recording that still runs.
    fn cuts(&self) -> Result<Arc<Cuts>, String> {
        let alive = self.alive();
        self.inner.as_ref().filter(|_| alive).map(|r| r.cuts()).ok_or_else(|| super::CANNOT_PAUSE.to_string())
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
    /// A lost stream counts at once: ffmpeg may still be busy with the sound.
    fn alive(&self) -> bool {
        !self.ended.load(SeqCst) && self.inner.as_ref().is_some_and(|r| r.alive())
    }
    fn pause(&mut self) -> Result<(), String> {
        self.cuts()?.pause(Instant::now());
        Ok(())
    }
    fn resume(&mut self) -> Result<(), String> {
        self.cuts()?.resume(Instant::now());
        Ok(())
    }
    fn info(&self) -> String {
        self.inner.as_ref().map(|r| r.info()).unwrap_or_default()
    }
    fn lag_flag(&self) -> Option<Arc<AtomicBool>> {
        self.inner.as_ref().and_then(|r| r.lag_flag())
    }
    fn warning_slot(&self) -> Option<Warning> {
        Some(self.warning.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::pacer::PixFmt;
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
        let got = crate::capture::mkv::frames(&std::fs::read(&out).unwrap());
        assert!(got.len() >= 2 && got.iter().all(|(_, px)| px.len() == 32), "whole frames only: {got:?}");
        let note = slot.lock().unwrap().take().expect("the user is told why it stopped");
        assert_eq!(note, crate::i18n::tr(PORTAL_STREAM_ENDED));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_stopped_share_ends_the_recording_while_ffmpeg_is_still_busy() {
        let d = scratch("gone");
        std::fs::create_dir_all(&d).unwrap();
        // like ffmpeg with sound still coming in: it outlives the end of the video
        let prog = fake_ffmpeg("l24-gone", "echo 'Stream mapping:' >&2; cat <&3 >/dev/null; read x; exit 0");
        let cap = PortalCapture { frames: Box::new(FakeFrames(Mutex::new([FrameEvent::Ended].into()))), size: (4, 2), first: Some(frame(4, 2, 1)), token_rejected: false, keepalive: Box::new(()) };
        let s = Settings { audio: crate::settings::AudioSource::None, fps: 30, ..Settings::default() };
        let rec = start_with(&prog, Encoder::Software, &s, &d.join("out.mp4"), cap).unwrap();
        let t = Instant::now();
        while rec.alive() && t.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!rec.alive(), "the lost stream must be noticed without waiting for ffmpeg");
        let slot = rec.warning_slot().unwrap();
        Box::new(rec).stop().unwrap();
        assert_eq!(slot.lock().unwrap().as_deref(), Some(&*crate::i18n::tr(PORTAL_STREAM_ENDED)));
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
        assert!(!crate::capture::mkv::frames(&std::fs::read(&out).unwrap()).is_empty());
        assert!(slot.lock().unwrap().is_none());
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// A synthetic screen that changes all the time and never ends.
    struct Moving(std::sync::atomic::AtomicU8);

    impl FrameSource for Moving {
        fn recv(&self, t: Duration) -> FrameEvent {
            std::thread::sleep(t.min(Duration::from_millis(30)));
            FrameEvent::Frame(frame(64, 48, self.0.fetch_add(3, SeqCst)))
        }
    }

    /// Real ffmpeg, synthetic pictures, no sound: the paused second is not in the file.
    #[test]
    fn a_paused_span_is_not_in_the_saved_file() {
        let d = scratch("pause");
        std::fs::create_dir_all(&d).unwrap();
        for stop_paused in [false, true] {
            let out = d.join(format!("p{stop_paused}.mp4"));
            let cap = PortalCapture { frames: Box::new(Moving(Default::default())), size: (64, 48), first: Some(frame(64, 48, 1)), token_rejected: false, keepalive: Box::new(()) };
            let s = Settings { audio: crate::settings::AudioSource::None, fps: 30, codec: crate::settings::Codec::H264, ..Settings::default() };
            let mut rec = crate::engine::ffmpeg_args::with_software("libopenh264", || start_with("ffmpeg", Encoder::Software, &s, &out, cap)).unwrap();
            std::thread::sleep(Duration::from_millis(1500));
            rec.pause().unwrap();
            std::thread::sleep(Duration::from_millis(1500));
            if !stop_paused {
                rec.resume().unwrap();
                std::thread::sleep(Duration::from_millis(1000));
            }
            assert!(rec.alive());
            let slow = rec.lag_flag().unwrap();
            Box::new(rec).stop().unwrap();
            assert!(!slow.load(SeqCst), "a pause is not the encoder falling behind");
            let secs = crate::editor::probe::probe_lenient(&out).unwrap().duration_s;
            let want = if stop_paused { 1.5 } else { 2.5 };
            assert!((want - 0.5..want + 0.4).contains(&secs), "stop_paused={stop_paused}: {secs} s, wanted about {want}");
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// The recording's argv, pump and sound writer on synthetic pictures and a synthetic tone, paused in the middle: picture
    /// and sound lose the same span, so they end together.
    #[test]
    fn sound_and_picture_stay_together_across_a_pause() {
        use std::io::{BufRead, BufReader};
        let d = scratch("avsync");
        std::fs::create_dir_all(&d).unwrap();
        let out = d.join("av.mp4");
        let s = Settings { fps: 30, codec: crate::settings::Codec::H264, capture_size: Some((64, 48)), ..Settings::default() };
        let args = crate::engine::ffmpeg_args::with_software("libopenh264", || {
            crate::engine::ffmpeg_args::build_args_piped(&s, Encoder::Software, true, &out, crate::engine::video_input::pipe::args()).unwrap()
        });
        let mut cmd = std::process::Command::new("ffmpeg");
        cmd.args(["-hide_banner", "-nostats"]).args(args).stdin(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
        let mut fd3 = crate::engine::video_input::pipe::attach_fd3(&mut cmd).unwrap();
        let mut child = cmd.spawn().unwrap();
        fd3.close_read_end();
        let (gate, cuts, stop) = (Arc::new(OnceLock::new()), Arc::new(Cuts::default()), Arc::new(AtomicBool::new(false)));
        let (err, g) = (child.stderr.take().unwrap(), gate.clone());
        let reader = std::thread::spawn(move || {
            for l in BufReader::new(err).split(b'\n').map_while(Result::ok) {
                if l.starts_with(b"Stream mapping:") {
                    let _ = g.set(Instant::now());
                }
            }
        });
        let video = {
            let (gate, cuts, stop, out) = (gate.clone(), cuts.clone(), stop.clone(), fd3.writer);
            let frames = Box::new(Moving(Default::default()));
            std::thread::spawn(move || pump(frames, Some(frame(64, 48, 1)), (64, 48), 30, out, &stop, &AtomicBool::new(false), &gate, &cuts))
        };
        let sound = {
            let (pipe, gate, cuts, stop) = (std::sync::Mutex::new(child.stdin.take()), gate.clone(), cuts.clone(), stop.clone());
            std::thread::spawn(move || {
                let mut sent = None;
                while !stop.load(SeqCst) {
                    std::thread::sleep(Duration::from_millis(5));
                    let Some(zero) = gate.get() else { continue };
                    // 10 ms blocks of 48 kHz stereo, as many as the clock says are due
                    let due = zero.elapsed().as_millis() as u64 / 10;
                    for _ in sent.replace(due).unwrap_or(0)..due {
                        ffmpeg::write_samples(&pipe, &cuts, &[0.1f32; 960]);
                    }
                }
            })
        };
        // the timeline starts when ffmpeg is ready, not when it was spawned: on a loaded machine that is seconds later
        let ready = Instant::now() + Duration::from_secs(60);
        while gate.get().is_none() {
            assert!(Instant::now() < ready, "ffmpeg never mapped the streams");
            std::thread::sleep(Duration::from_millis(5));
        }
        let zero = *gate.get().unwrap();
        std::thread::sleep(Duration::from_millis(1500));
        let paused = Instant::now();
        cuts.pause(paused);
        std::thread::sleep(Duration::from_millis(1500));
        let resumed = Instant::now();
        cuts.resume(resumed);
        std::thread::sleep(Duration::from_millis(1500));
        // what the clock says was recorded: a sleep may overrun
        let recorded = ((paused - zero) + resumed.elapsed()).as_secs_f64();
        stop.store(true, SeqCst);
        video.join().unwrap();
        sound.join().unwrap();
        assert!(child.wait().unwrap().success());
        reader.join().unwrap();
        let secs = |stream: &str| -> f64 {
            let o = std::process::Command::new("ffprobe").args(["-v", "error", "-select_streams", stream, "-show_entries", "stream=duration", "-of", "csv=p=0"]).arg(&out).output().unwrap();
            String::from_utf8_lossy(&o.stdout).trim().parse().unwrap()
        };
        let (v, a) = (secs("v:0"), secs("a:0"));
        assert!((v - a).abs() < 0.25, "picture {v} s, sound {a} s");
        assert!((v - recorded).abs() < 0.6, "about {recorded} s were recorded, the file has {v} s");
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// Runs the pump for `secs` over `frames`; returns what ffmpeg would read.
    fn pumped(frames: Box<dyn FrameSource>, secs: f64) -> Vec<(u64, Vec<u8>)> {
        let stop = Arc::new(AtomicBool::new(false));
        let gate = Arc::new(std::sync::OnceLock::new());
        gate.set(Instant::now()).unwrap();
        let (st, mut got) = (stop.clone(), Vec::new());
        let timer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs_f64(secs));
            st.store(true, SeqCst);
        });
        pump(frames, Some(frame(4, 2, 1)), (4, 2), 30, &mut got, &stop, &AtomicBool::new(false), &gate, &Cuts::default());
        timer.join().unwrap();
        crate::capture::mkv::frames(&got)
    }

    /// Nothing moves for `.0`, then every `recv` brings a new picture.
    struct After(Instant, Duration);

    impl FrameSource for After {
        fn recv(&self, t: Duration) -> FrameEvent {
            std::thread::sleep(t);
            if self.0.elapsed() < self.1 { FrameEvent::Timeout } else { FrameEvent::Frame(frame(4, 2, 2)) }
        }
    }

    #[test]
    fn a_static_screen_is_not_sent_again_and_again() {
        let got = pumped(Box::new(After(Instant::now(), Duration::from_secs(60))), 1.0);
        assert!((4..=10).contains(&got.len()), "a few keep-alive pictures, not 30: {}", got.len());
        let times: Vec<u64> = got.iter().map(|g| g.0).collect();
        assert!(times.windows(2).all(|w| w[1] > w[0] && w[1] - w[0] <= 350), "{times:?}");
        assert!((950..=1300).contains(times.last().unwrap()), "the picture is held until the stop: {times:?}");
    }

    #[test]
    fn a_moving_screen_is_sent_at_the_frame_rate() {
        let got = pumped(Box::new(After(Instant::now(), Duration::ZERO)), 1.0);
        assert!((20..=36).contains(&got.len()), "{}", got.len());
    }
}
