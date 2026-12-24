//! ScreenCaptureKit: the screen as a `FrameSource` for the shared frame pump, and the system sound as an audio
//! `Stream`. Two separate `SCStream`s, so that sound alone needs no video and the video seam stays as on Linux.
use super::pure::{source_rect, stereo, window_video, SourceRect};
use super::{display, windows};
use crate::audio::capture::Stream;
use crate::capture::pacer::{Frame, FrameEvent, PixFmt};
use crate::engine::frame_capture::{FrameCapture, FrameSource};
use crate::engine::CaptureSource;
use block2::RcBlock;
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{define_class, msg_send, AllocAnyThread, DefinedClass};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::CGPreflightScreenCaptureAccess;
use objc2_core_media::{CMAudioFormatDescriptionGetStreamBasicDescription, CMSampleBuffer, CMTime};
use objc2_core_video::{
    CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow, CVPixelBufferGetHeight, CVPixelBufferGetWidth,
    CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress,
};
use objc2_foundation::{NSArray, NSError, NSObject, NSObjectProtocol};
use objc2_screen_capture_kit::{SCContentFilter, SCDisplay, SCShareableContent, SCStream, SCStreamConfiguration, SCStreamDelegate, SCStreamOutput, SCStreamOutputType, SCWindow};
use std::cell::Cell;
use std::ptr::NonNull;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::time::{Duration, Instant};

pub const SCREEN_DENIED: &str = "Screen recording is not allowed: turn it on in System Settings > Privacy & Security > Screen & System Audio Recording, then start the app again"; // tr
const NO_DISPLAY: &str = "No display found"; // tr
const NO_WINDOW: &str = "The window is no longer there; choose it again"; // tr
const NO_ANSWER: &str = "ScreenCaptureKit did not answer"; // tr
const FAILED: &str = "Screen capture failed: {0}"; // tr
/// How often a window that sends no pictures is looked for.
const LOOK: Duration = Duration::from_secs(1);
/// ScreenCaptureKit answers through completion handlers; a silent one must not hang a start or a stop.
const ANSWER_WAIT: Duration = Duration::from_secs(10);
const BGRA: u32 = u32::from_be_bytes(*b"BGRA");
const NON_INTERLEAVED: u32 = 1 << 5;
const RATE: isize = 48_000;

enum Sink {
    Video(SyncSender<FrameEvent>),
    Audio(SyncSender<Vec<f32>>),
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements and the class implements no `Drop`.
    #[unsafe(super(NSObject))]
    #[name = "RecorderStreamOutput"]
    #[ivars = Sink]
    struct Output;

    unsafe impl NSObjectProtocol for Output {}

    unsafe impl SCStreamOutput for Output {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn output(&self, _stream: &SCStream, sample: &CMSampleBuffer, kind: SCStreamOutputType) {
            // a full queue drops the newest: the capture queue must never block
            match self.ivars() {
                Sink::Video(tx) if kind == SCStreamOutputType::Screen => {
                    if let Some(f) = frame_of(sample) {
                        let _ = tx.try_send(FrameEvent::Frame(f));
                    }
                }
                Sink::Audio(tx) if kind == SCStreamOutputType::Audio => {
                    if let Some(s) = samples_of(sample) {
                        let _ = tx.try_send(s);
                    }
                }
                _ => {}
            }
        }
    }

    unsafe impl SCStreamDelegate for Output {
        #[unsafe(method(stream:didStopWithError:))]
        fn stopped(&self, _stream: &SCStream, _error: &NSError) {
            if let Sink::Video(tx) = self.ivars() {
                let _ = tx.try_send(FrameEvent::Ended);
            }
        }
    }
);

/// The pixels of one complete frame; an idle one carries no image and gives `None`.
fn frame_of(sample: &CMSampleBuffer) -> Option<Frame> {
    // SAFETY: the sample buffer is valid for the duration of the callback.
    let image = unsafe { sample.image_buffer() }?;
    // SAFETY: locked below before the base address is read, unlocked after the copy.
    if unsafe { CVPixelBufferLockBaseAddress(&image, CVPixelBufferLockFlags::ReadOnly) } != 0 {
        return None;
    }
    let (w, h, stride) = (CVPixelBufferGetWidth(&image), CVPixelBufferGetHeight(&image), CVPixelBufferGetBytesPerRow(&image));
    let base = CVPixelBufferGetBaseAddress(&image).cast::<u8>();
    // SAFETY: a locked, non-planar BGRA buffer holds `stride * h` readable bytes from `base`.
    let data = (!base.is_null() && stride >= w * 4).then(|| unsafe { std::slice::from_raw_parts(base, stride * h) }.to_vec());
    // SAFETY: matches the lock above.
    unsafe { CVPixelBufferUnlockBaseAddress(&image, CVPixelBufferLockFlags::ReadOnly) };
    Some(Frame { w: w as u32, h: h as u32, stride, format: PixFmt::Bgra, data: data? })
}

/// One audio buffer as interleaved stereo floats at 48 kHz (what the stream is configured for).
fn samples_of(sample: &CMSampleBuffer) -> Option<Vec<f32>> {
    // SAFETY: the sample buffer is valid for the duration of the callback; the description pointer lives as long.
    let (channels, planar, block) = unsafe {
        let format = sample.format_description()?;
        let asbd = CMAudioFormatDescriptionGetStreamBasicDescription(&format).as_ref()?;
        (asbd.mChannelsPerFrame as usize, asbd.mFormatFlags & NON_INTERLEAVED != 0, sample.data_buffer()?)
    };
    // SAFETY: the block buffer is retained by `block`.
    let len = unsafe { block.data_length() };
    let mut data = vec![0f32; len / 4];
    let dest = NonNull::new(data.as_mut_ptr().cast())?;
    // SAFETY: `dest` has room for the `data.len() * 4` bytes asked for.
    let r = unsafe { block.copy_data_bytes(0, data.len() * 4, dest) };
    (r == 0).then(|| stereo(&data, channels, planar))
}

/// Refuses without Screen Recording permission; asking shows the system's prompt once.
fn permission() -> Result<(), String> {
    if CGPreflightScreenCaptureAccess() || super::request_screen() {
        Ok(())
    } else {
        Err(crate::i18n::tr(SCREEN_DENIED).into_owned())
    }
}

fn describe(e: *mut NSError) -> Option<String> {
    // SAFETY: a completion handler's error is nil or a valid NSError for the duration of the call.
    unsafe { e.as_ref() }.map(|e| e.localizedDescription().to_string())
}

struct Content(Retained<SCShareableContent>);
// SAFETY: SCShareableContent is an immutable snapshot, handed once from the completion queue to the caller.
unsafe impl Send for Content {}

/// What can be captured right now.
fn content() -> Result<Retained<SCShareableContent>, String> {
    let (tx, rx) = mpsc::sync_channel(1);
    let done = RcBlock::new(move |content: *mut SCShareableContent, error: *mut NSError| {
        // SAFETY: nil or a valid object the handler may retain.
        let got = unsafe { Retained::retain(content) }.map(Content);
        let _ = tx.try_send(got.ok_or_else(|| describe(error)));
    });
    // SAFETY: the block has the signature the method declares.
    unsafe { SCShareableContent::getShareableContentWithCompletionHandler(&done) };
    match rx.recv_timeout(ANSWER_WAIT) {
        Ok(Ok(c)) => Ok(c.0),
        Ok(Err(e)) => Err(e.map_or_else(|| crate::i18n::tr(NO_DISPLAY).into_owned(), failed)),
        Err(_) => Err(crate::i18n::tr(NO_ANSWER).into_owned()),
    }
}

fn failed(why: String) -> String {
    crate::i18n::trf(FAILED, &[&why])
}

/// The display `id` as ScreenCaptureKit knows it.
fn sc_display(id: u32) -> Result<(Retained<SCShareableContent>, Retained<SCDisplay>), String> {
    let content = content()?;
    // SAFETY: plain property reads.
    let found = unsafe { content.displays().iter().find(|d| d.displayID() == id) };
    found.map(|d| (content, d)).ok_or_else(|| crate::i18n::tr(NO_DISPLAY).into_owned())
}

/// The window `id` as ScreenCaptureKit knows it.
fn sc_window(id: u64) -> Result<Retained<SCWindow>, String> {
    let content = content()?;
    // SAFETY: plain property reads.
    let found = unsafe { content.windows().iter().find(|w| u64::from(w.windowID()) == id) };
    found.ok_or_else(|| crate::i18n::tr(NO_WINDOW).into_owned())
}

/// Everything on `display` but the recording strip.
fn whole_display(content: &SCShareableContent, display: &SCDisplay) -> Retained<SCContentFilter> {
    let strip = windows::left_out();
    // SAFETY: plain property reads.
    let out: Vec<Retained<SCWindow>> = unsafe { content.windows().iter().filter(|w| w.windowID() == strip).collect() };
    if strip != 0 && out.is_empty() {
        eprintln!("recording indicator: cannot be excluded from capture; it may appear in the video");
    }
    // SAFETY: a valid display and windows of the same snapshot.
    unsafe { SCContentFilter::initWithDisplay_excludingWindows(SCContentFilter::alloc(), display, &NSArray::from_retained_slice(&out)) }
}

fn wait(call: impl FnOnce(&block2::DynBlock<dyn Fn(*mut NSError)>)) -> Result<(), String> {
    let (tx, rx) = mpsc::sync_channel(1);
    let done = RcBlock::new(move |error: *mut NSError| {
        let _ = tx.try_send(describe(error));
    });
    call(&done);
    match rx.recv_timeout(ANSWER_WAIT) {
        Ok(None) => Ok(()),
        Ok(Some(e)) => Err(failed(e)),
        Err(_) => Err(crate::i18n::tr(NO_ANSWER).into_owned()),
    }
}

/// A running capture; dropping it stops it.
struct Running {
    stream: Retained<SCStream>,
    _output: Retained<Output>,
}

// SAFETY: SCStream is documented as usable from any thread; the output object only holds channel senders.
unsafe impl Send for Running {}

impl Running {
    fn start(filter: &SCContentFilter, config: &SCStreamConfiguration, sink: Sink, kind: SCStreamOutputType) -> Result<Running, String> {
        let output = Output::alloc().set_ivars(sink);
        // SAFETY: NSObject's init.
        let output: Retained<Output> = unsafe { msg_send![super(output), init] };
        let queue = DispatchQueue::new("recorder.capture", None);
        // SAFETY: valid filter, configuration, delegate and queue; the stream retains what it needs, `Running` keeps
        // the output alive as long as the stream.
        let stream = unsafe {
            let stream = SCStream::initWithFilter_configuration_delegate(SCStream::alloc(), filter, config, Some(ProtocolObject::from_ref(&*output)));
            stream
                .addStreamOutput_type_sampleHandlerQueue_error(ProtocolObject::from_ref(&*output), kind, Some(&queue))
                .map_err(|e| failed(e.localizedDescription().to_string()))?;
            stream
        };
        // SAFETY: the block has the signature the method declares.
        wait(|done| unsafe { stream.startCaptureWithCompletionHandler(Some(done)) })?;
        Ok(Running { stream, _output: output })
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        // SAFETY: the block has the signature the method declares. A stream the system already stopped answers with an
        // error: nothing to do about it.
        let _ = wait(|done| unsafe { self.stream.stopCaptureWithCompletionHandler(Some(done)) });
    }
}

struct Screen {
    frames: Receiver<FrameEvent>,
    /// The captured window and when it was last looked for: a closed one may just fall silent.
    window: Option<(u32, Cell<Instant>)>,
}

impl FrameSource for Screen {
    fn recv(&self, timeout: Duration) -> FrameEvent {
        match self.frames.recv_timeout(timeout) {
            Ok(e) => e,
            Err(RecvTimeoutError::Timeout) => match &self.window {
                Some((id, looked)) if looked.get().elapsed() >= LOOK => {
                    looked.set(Instant::now());
                    if windows::exists(*id) { FrameEvent::Timeout } else { FrameEvent::Ended }
                }
                _ => FrameEvent::Timeout,
            },
            Err(RecvTimeoutError::Disconnected) => FrameEvent::Ended,
        }
    }
}

/// A fresh configuration for pictures of `out` pixels.
fn video_config(out: (u32, u32), fps: u32) -> Retained<SCStreamConfiguration> {
    // SAFETY: plain setters on a fresh configuration.
    unsafe {
        let c = SCStreamConfiguration::new();
        c.setWidth(out.0 as usize);
        c.setHeight(out.1 as usize);
        c.setPixelFormat(BGRA);
        c.setMinimumFrameInterval(CMTime::new(1, fps.max(1) as i32));
        c.setShowsCursor(true);
        c.setQueueDepth(5);
        c
    }
}

/// Pixels per point of the display that holds the middle of `frame` (points).
fn scale_at(frame: CGRect) -> f64 {
    let (x, y) = (frame.origin.x + frame.size.width / 2.0, frame.origin.y + frame.size.height / 2.0);
    let holds = |m: &crate::capture::area::Monitor| {
        let (r, scale) = display::geometry(m.handle as u32);
        let at = |v: f64| (v * scale) as i32;
        ((r.x..r.x + r.w).contains(&at(x)) && (r.y..r.y + r.h).contains(&at(y))).then_some(scale)
    };
    display::monitors().iter().find_map(holds).unwrap_or_else(|| display::geometry(display::main_id()).1)
}

/// Starts capturing the screen of `source` (`Fullscreen`: the main display; `Area`: a part of one; `Window`: one
/// window, at the size it has now). Blocking.
pub fn screen_source(source: &CaptureSource, fps: u32) -> Result<FrameCapture, String> {
    let (filter, config, size, window) = match *source {
        CaptureSource::Window { hwnd } => {
            permission()?;
            let shown = sc_window(hwnd)?;
            // SAFETY: plain property reads.
            let frame = unsafe { shown.frame() };
            let out = window_video((frame.size.width, frame.size.height), scale_at(frame)).ok_or_else(|| crate::i18n::tr(NO_WINDOW).into_owned())?;
            // SAFETY: a valid window.
            let filter = unsafe { SCContentFilter::initWithDesktopIndependentWindow(SCContentFilter::alloc(), &shown) };
            (filter, video_config(out, fps), out, Some((hwnd as u32, Cell::new(Instant::now()))))
        }
        CaptureSource::Fullscreen | CaptureSource::Area { .. } => {
            let (id, crop) = match *source {
                CaptureSource::Area { hmonitor, crop } => (hmonitor as u32, crop),
                _ => (display::main_id(), [0; 4]),
            };
            permission()?;
            let (content, shown) = sc_display(id)?;
            let (rect, scale) = display::geometry(id);
            let SourceRect { x, y, w, h, out } = source_rect(crop, (rect.w as u32, rect.h as u32), scale).ok_or_else(|| crate::i18n::tr(NO_DISPLAY).into_owned())?;
            let config = video_config(out, fps);
            // SAFETY: a plain setter.
            unsafe { config.setSourceRect(CGRect::new(CGPoint::new(x, y), CGSize::new(w, h))) };
            (whole_display(&content, &shown), config, out, None)
        }
        _ => return Err(crate::engine::video_input::NO_CAPTURE_BACKEND.into()),
    };
    // the pacer keeps only the newest picture: a short queue is enough
    let (tx, rx) = mpsc::sync_channel(4);
    let running = Running::start(&filter, &config, Sink::Video(tx), SCStreamOutputType::Screen)?;
    Ok(FrameCapture { frames: Box::new(Screen { frames: rx, window }), size, first: None, note: None, keepalive: Box::new(running) })
}

struct Loopback {
    rx: Receiver<Vec<f32>>,
    _running: Running,
}

impl Stream for Loopback {
    fn read(&mut self) -> Result<Vec<f32>, ()> {
        match self.rx.recv_timeout(Duration::from_millis(100)) {
            Ok(s) => Ok(s),
            Err(RecvTimeoutError::Timeout) => Ok(Vec::new()),
            Err(RecvTimeoutError::Disconnected) => Err(()),
        }
    }
}

/// Everything the Mac plays, except this app. Blocking.
pub(crate) fn system_sound() -> Result<Box<dyn Stream>, String> {
    permission()?;
    let (content, shown) = sc_display(display::main_id())?;
    // SAFETY: plain setters on a fresh configuration. No screen output is added: the tiny, slow video is discarded.
    let config = unsafe {
        let c = SCStreamConfiguration::new();
        c.setWidth(2);
        c.setHeight(2);
        c.setMinimumFrameInterval(CMTime::new(1, 1));
        c.setCapturesAudio(true);
        c.setExcludesCurrentProcessAudio(true);
        c.setSampleRate(RATE);
        c.setChannelCount(2);
        c
    };
    let (tx, rx) = mpsc::sync_channel(100);
    let running = Running::start(&whole_display(&content, &shown), &config, Sink::Audio(tx), SCStreamOutputType::Audio)?;
    Ok(Box::new(Loopback { rx, _running: running }))
}
