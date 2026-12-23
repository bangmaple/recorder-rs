//! ScreenCaptureKit: the screen as a `FrameSource` for the shared frame pump, and the system sound as an audio
//! `Stream`. Two separate `SCStream`s, so that sound alone needs no video and the video seam stays as on Linux.
use super::display;
use super::pure::{source_rect, stereo, SourceRect};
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
use objc2_core_graphics::{CGPreflightScreenCaptureAccess, CGRequestScreenCaptureAccess};
use objc2_core_media::{CMAudioFormatDescriptionGetStreamBasicDescription, CMSampleBuffer, CMTime};
use objc2_core_video::{
    CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow, CVPixelBufferGetHeight, CVPixelBufferGetWidth,
    CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress,
};
use objc2_foundation::{NSArray, NSError, NSObject, NSObjectProtocol};
use objc2_screen_capture_kit::{SCContentFilter, SCDisplay, SCShareableContent, SCStream, SCStreamConfiguration, SCStreamDelegate, SCStreamOutput, SCStreamOutputType};
use std::ptr::NonNull;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::time::Duration;

pub const SCREEN_DENIED: &str = "Screen recording is not allowed: turn it on in System Settings > Privacy & Security > Screen & System Audio Recording, then start the app again"; // tr
const NO_DISPLAY: &str = "No display found";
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
    if CGPreflightScreenCaptureAccess() || CGRequestScreenCaptureAccess() {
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

/// The display `id` as ScreenCaptureKit knows it.
fn sc_display(id: u32) -> Result<Retained<SCDisplay>, String> {
    let (tx, rx) = mpsc::sync_channel(1);
    let done = RcBlock::new(move |content: *mut SCShareableContent, error: *mut NSError| {
        // SAFETY: nil or a valid object the handler may retain.
        let got = unsafe { Retained::retain(content) }.map(Content);
        let _ = tx.try_send(got.ok_or_else(|| describe(error).unwrap_or_else(|| NO_DISPLAY.into())));
    });
    // SAFETY: the block has the signature the method declares.
    unsafe { SCShareableContent::getShareableContentWithCompletionHandler(&done) };
    let content = rx.recv_timeout(ANSWER_WAIT).map_err(|_| "ScreenCaptureKit did not answer".to_string())??;
    // SAFETY: plain property reads.
    let found = unsafe { content.0.displays().iter().find(|d| d.displayID() == id) };
    found.ok_or_else(|| NO_DISPLAY.into())
}

fn wait(what: &str, call: impl FnOnce(&block2::DynBlock<dyn Fn(*mut NSError)>)) -> Result<(), String> {
    let (tx, rx) = mpsc::sync_channel(1);
    let done = RcBlock::new(move |error: *mut NSError| {
        let _ = tx.try_send(describe(error));
    });
    call(&done);
    match rx.recv_timeout(ANSWER_WAIT) {
        Ok(None) => Ok(()),
        Ok(Some(e)) => Err(format!("{what}: {e}")),
        Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => Err(format!("{what}: ScreenCaptureKit did not answer")),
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
    fn start(display: &SCDisplay, config: &SCStreamConfiguration, sink: Sink, kind: SCStreamOutputType) -> Result<Running, String> {
        let output = Output::alloc().set_ivars(sink);
        // SAFETY: NSObject's init.
        let output: Retained<Output> = unsafe { msg_send![super(output), init] };
        let queue = DispatchQueue::new("recorder.capture", None);
        // SAFETY: valid display, configuration, delegate and queue; the stream retains what it needs, `Running` keeps
        // the output alive as long as the stream.
        let stream = unsafe {
            let filter = SCContentFilter::initWithDisplay_excludingWindows(SCContentFilter::alloc(), display, &NSArray::new());
            let stream = SCStream::initWithFilter_configuration_delegate(SCStream::alloc(), &filter, config, Some(ProtocolObject::from_ref(&*output)));
            stream
                .addStreamOutput_type_sampleHandlerQueue_error(ProtocolObject::from_ref(&*output), kind, Some(&queue))
                .map_err(|e| format!("screen capture: {}", e.localizedDescription()))?;
            stream
        };
        // SAFETY: the block has the signature the method declares.
        wait("screen capture", |done| unsafe { stream.startCaptureWithCompletionHandler(Some(done)) })?;
        Ok(Running { stream, _output: output })
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        // SAFETY: the block has the signature the method declares. A stream the system already stopped answers with an
        // error: nothing to do about it.
        let _ = wait("screen capture", |done| unsafe { self.stream.stopCaptureWithCompletionHandler(Some(done)) });
    }
}

struct Screen(Receiver<FrameEvent>);

impl FrameSource for Screen {
    fn recv(&self, timeout: Duration) -> FrameEvent {
        match self.0.recv_timeout(timeout) {
            Ok(e) => e,
            Err(RecvTimeoutError::Timeout) => FrameEvent::Timeout,
            Err(RecvTimeoutError::Disconnected) => FrameEvent::Ended,
        }
    }
}

/// Starts capturing the screen of `source` (`Fullscreen`: the main display; `Area`: a part of one). Blocking.
pub fn screen_source(source: &CaptureSource, fps: u32) -> Result<FrameCapture, String> {
    let (id, crop) = match *source {
        CaptureSource::Fullscreen => (display::main_id(), [0; 4]),
        CaptureSource::Area { hmonitor, crop } => (hmonitor as u32, crop),
        _ => return Err(crate::engine::video_input::NO_CAPTURE_BACKEND.into()),
    };
    permission()?;
    let shown = sc_display(id)?;
    let (rect, scale) = display::geometry(id);
    let SourceRect { x, y, w, h, out } = source_rect(crop, (rect.w as u32, rect.h as u32), scale).ok_or(NO_DISPLAY)?;
    // SAFETY: plain setters on a fresh configuration.
    let config = unsafe {
        let c = SCStreamConfiguration::new();
        c.setSourceRect(CGRect::new(CGPoint::new(x, y), CGSize::new(w, h)));
        c.setWidth(out.0 as usize);
        c.setHeight(out.1 as usize);
        c.setPixelFormat(BGRA);
        c.setMinimumFrameInterval(CMTime::new(1, fps.max(1) as i32));
        c.setShowsCursor(true);
        c.setQueueDepth(5);
        c
    };
    // the pacer keeps only the newest picture: a short queue is enough
    let (tx, rx) = mpsc::sync_channel(4);
    let running = Running::start(&shown, &config, Sink::Video(tx), SCStreamOutputType::Screen)?;
    crate::platform::note_stream_size(out);
    Ok(FrameCapture { frames: Box::new(Screen(rx)), size: out, first: None, note: None, keepalive: Box::new(running) })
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
    let shown = sc_display(display::main_id())?;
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
    let running = Running::start(&shown, &config, Sink::Audio(tx), SCStreamOutputType::Audio)?;
    Ok(Box::new(Loopback { rx, _running: running }))
}
