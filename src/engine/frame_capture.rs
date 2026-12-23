//! Screen recording from a source that delivers pictures itself (PipeWire on Linux, ScreenCaptureKit on macOS): the
//! pacer samples them at the frame rate and a writer thread feeds the changed ones, with their times, to ffmpeg on fd 3.
use super::ffmpeg::{self, Cuts, FfmpegRecorder};
use super::{Recorder, Warning};
use crate::capture::mkv;
use crate::capture::pacer::{Frame, FrameEvent, Pacer};
use crate::engine::ffmpeg_args::Encoder;
use crate::settings::Settings;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub const STREAM_ENDED: &str = "Screen sharing was stopped by the system; the recording up to that point was saved"; // tr
/// Where frames come from: PipeWire in production, a fake in tests.
pub trait FrameSource: Send {
    fn recv(&self, timeout: Duration) -> FrameEvent;
}

/// A granted screen: the open frame stream and what is needed to keep it alive and to size the video.
pub struct FrameCapture {
    pub frames: Box<dyn FrameSource>,
    /// Even width and height of the first frame; every later frame is fitted into it.
    pub size: (u32, u32),
    /// A frame that arrived while waiting for the size (not lost).
    pub first: Option<Frame>,
    /// A status note about how the screen was obtained (msgid).
    pub note: Option<&'static str>,
    /// Closing the capture session ends the stream: held until the recording is over.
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

pub struct FrameRecorder {
    inner: Option<FfmpegRecorder>,
    stop: Arc<AtomicBool>,
    ended: Arc<AtomicBool>,
    pump: Option<JoinHandle<()>>,
    warning: Warning,
    keepalive: Option<Box<dyn Send>>,
}

/// An unchanged picture is sent again this often: ffmpeg needs input to keep the file growing, and it must be less than
/// the `-shortest` buffer.
pub(crate) const KEEPALIVE: Duration = Duration::from_millis(200);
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
pub(crate) fn pump(frames: Box<dyn FrameSource>, first: Option<Frame>, size: (u32, u32), fps: u32, out: impl Write, stop: &AtomicBool, ended: &AtomicBool, gate: &OnceLock<Instant>, cuts: &Cuts) {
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
pub fn start_with(program: &str, enc: Encoder, s: &Settings, out: &Path, cap: FrameCapture) -> Result<FrameRecorder, String> {
    let video_in = super::video_input::pipe::args();
    let s = &Settings { capture_size: Some(cap.size), ..s.clone() };
    #[cfg_attr(not(windows), allow(unused_mut))]
    let (mut rec, mut writer) = ffmpeg::start_with_pipe(program, enc, s, out, video_in)?;
    rec.add_note(cap.note.map(crate::i18n::tr).as_deref());
    let (stop, ended) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
    #[cfg(windows)]
    writer.stop_on(stop.clone());
    let (st, en, fps) = (stop.clone(), ended.clone(), s.fps);
    let FrameCapture { frames, size, first, keepalive, .. } = cap;
    let (gate, cuts) = (rec.gate(), rec.cuts());
    let pump = std::thread::Builder::new()
        .name("frame-pump".into())
        .spawn(move || pump(frames, first, size, fps, writer, &st, &en, &gate, &cuts))
        .map_err(|e| format!("cannot start the frame writer: {e}"))?;
    Ok(FrameRecorder { inner: Some(rec), stop, ended, pump: Some(pump), warning: Warning::default(), keepalive: Some(keepalive) })
}

impl FrameRecorder {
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

impl Drop for FrameRecorder {
    fn drop(&mut self) {
        match self.inner.take() {
            Some(inner) => _ = Box::new(inner).stop_after(|| self.join_pump()),
            None => self.join_pump(),
        }
    }
}

impl Recorder for FrameRecorder {
    fn stop(mut self: Box<Self>) -> Result<(), String> {
        let was_ended = self.ended.load(SeqCst);
        let Some(inner) = self.inner.take() else { return Ok(()) };
        // the pipe closes with the pump: ffmpeg then finishes the file
        let r = Box::new(inner).stop_after(|| self.join_pump());
        if r.is_ok() && was_ended {
            *self.warning.lock().unwrap_or_else(|e| e.into_inner()) = Some(crate::i18n::tr(STREAM_ENDED).into_owned());
        }
        self.keepalive = None; // the capture session ends after the file is closed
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


#[cfg(all(test, unix))]
mod stop_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    struct Still;
    impl FrameSource for Still {
        fn recv(&self, timeout: Duration) -> FrameEvent {
            std::thread::sleep(timeout);
            FrameEvent::Timeout
        }
    }

    /// ffmpeg that neither reads its video input nor ends: the writer is stuck in a write, and Stop must still return.
    #[test]
    fn stop_returns_when_ffmpeg_stops_reading() {
        let dir = std::env::temp_dir().join(format!("rr-wedged-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fake = dir.join("ffmpeg");
        std::fs::write(&fake, "#!/bin/sh\nexec sleep 40\n").unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let first = Frame { w: 1920, h: 1080, stride: 7680, format: crate::capture::pacer::PixFmt::Bgrx, data: vec![0; 1920 * 1080 * 4] };
        let cap = FrameCapture { frames: Box::new(Still), size: (1920, 1080), first: Some(first), note: None, keepalive: Box::new(()) };
        let s = Settings { audio: crate::settings::AudioSource::None, ..Settings::default() };
        let rec = start_with(fake.to_str().unwrap(), Encoder::Software, &s, &dir.join("o.mp4"), cap).unwrap();
        std::thread::sleep(Duration::from_millis(500));
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(Box::new(rec).stop()));
        let stopped = rx.recv_timeout(Duration::from_secs(25));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(stopped.expect("Stop hung").is_err(), "a killed ffmpeg is an error");
    }
}
