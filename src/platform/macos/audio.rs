//! The microphone through AudioQueue (plain C): the queue converts whatever the device delivers to 48 kHz mono float.
//! System sound comes from ScreenCaptureKit (`sck`).
use super::pure::{mic_access, stereo};
use crate::audio::capture::{Device, Opener, Stream};
use block2::RcBlock;
use objc2::runtime::{AnyObject, Bool};
use objc2::{class, msg_send};
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

const NO_PER_APP: &str = "per-app audio capture is not available on macOS";
const MIC_FAILED: &str = "Cannot open the microphone (CoreAudio error {0})"; // tr
/// 10 ms of 48 kHz mono float.
const BUFFER_BYTES: u32 = 480 * 4;
const BUFFERS: usize = 8;
const CURRENT_DEVICE: u32 = u32::from_be_bytes(*b"aqcd");
const UTF8: u32 = 0x0800_0100;

#[repr(C)]
struct Format {
    rate: f64,
    format_id: u32,
    flags: u32,
    bytes_per_packet: u32,
    frames_per_packet: u32,
    bytes_per_frame: u32,
    channels: u32,
    bits: u32,
    reserved: u32,
}

/// The head of `AudioQueueBuffer`; only these fields are used.
#[repr(C)]
struct Buffer {
    capacity: u32,
    data: *mut c_void,
    size: u32,
}

type Queue = *mut c_void;
type Callback = unsafe extern "C" fn(*mut c_void, Queue, *mut Buffer, *const c_void, u32, *const c_void);

#[link(name = "AudioToolbox", kind = "framework")]
extern "C" {
    fn AudioQueueNewInput(format: *const Format, callback: Callback, user: *mut c_void, run_loop: *const c_void, mode: *const c_void, flags: u32, queue: *mut Queue) -> i32;
    fn AudioQueueSetProperty(queue: Queue, id: u32, data: *const c_void, size: u32) -> i32;
    fn AudioQueueAllocateBuffer(queue: Queue, size: u32, buffer: *mut *mut Buffer) -> i32;
    fn AudioQueueEnqueueBuffer(queue: Queue, buffer: *mut Buffer, descriptions: u32, packets: *const c_void) -> i32;
    fn AudioQueueStart(queue: Queue, when: *const c_void) -> i32;
    fn AudioQueueDispose(queue: Queue, immediate: u8) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFStringCreateWithBytes(allocator: *const c_void, bytes: *const u8, len: isize, encoding: u32, external: u8) -> *const c_void;
    fn CFRelease(o: *const c_void);
}

#[link(name = "AVFoundation", kind = "framework")]
extern "C" {
    static AVMediaTypeAudio: *const AnyObject;
}

/// `AVAuthorizationStatus` of the microphone. Reading it never prompts.
pub(crate) fn mic_status() -> i64 {
    // SAFETY: a class method of AVCaptureDevice taking the media type constant and returning NSInteger.
    let status: isize = unsafe { msg_send![class!(AVCaptureDevice), authorizationStatusForMediaType: AVMediaTypeAudio] };
    status as i64
}

/// Shows the system's microphone prompt, if it was never answered.
pub(crate) fn request_mic() {
    let done = RcBlock::new(|_granted: Bool| {});
    // SAFETY: a class method of AVCaptureDevice taking the media type constant and a `void (^)(BOOL)` block, which the
    // system copies.
    let _: () = unsafe { msg_send![class!(AVCaptureDevice), requestAccessForMediaType: AVMediaTypeAudio, completionHandler: &*done] };
}

/// Runs on the queue's own thread.
unsafe extern "C" fn filled(user: *mut c_void, queue: Queue, buffer: *mut Buffer, _time: *const c_void, _packets: u32, _desc: *const c_void) {
    // SAFETY: `user` is the boxed sender, freed only after the queue is disposed; `buffer` is one of the queue's.
    unsafe {
        let tx = &*user.cast::<Sender<Vec<f32>>>();
        let b = &*buffer;
        let mono = std::slice::from_raw_parts(b.data.cast::<f32>(), b.size as usize / 4);
        let _ = tx.send(stereo(mono, 1, false));
        AudioQueueEnqueueBuffer(queue, buffer, 0, null());
    }
}

struct Mic {
    queue: Queue,
    rx: Receiver<Vec<f32>>,
    tx: *mut Sender<Vec<f32>>,
}

impl Drop for Mic {
    fn drop(&mut self) {
        // SAFETY: an immediate dispose stops the queue synchronously, so no callback uses `tx` afterwards; both are
        // freed exactly once.
        unsafe {
            if !self.queue.is_null() {
                AudioQueueDispose(self.queue, 1);
            }
            drop(Box::from_raw(self.tx));
        }
    }
}

impl Stream for Mic {
    fn read(&mut self) -> Result<Vec<f32>, ()> {
        match self.rx.recv_timeout(Duration::from_millis(100)) {
            Ok(s) => Ok(s),
            Err(RecvTimeoutError::Timeout) => Ok(Vec::new()),
            Err(RecvTimeoutError::Disconnected) => Err(()),
        }
    }
}

fn check(status: i32) -> Result<(), String> {
    if status == 0 { Ok(()) } else { Err(crate::i18n::trf(MIC_FAILED, &[&status])) }
}

/// `uid`: a CoreAudio device UID (`InputDevice::id`); `None`: the default input.
fn open_input(uid: Option<&str>) -> Result<Box<dyn Stream>, String> {
    // "not asked yet" goes on: the first start of a queue is what asks
    mic_access(mic_status()).map_err(|e| crate::i18n::tr(e).into_owned())?;
    // native-endian packed float linear PCM, one channel
    let format = Format { rate: 48_000.0, format_id: u32::from_be_bytes(*b"lpcm"), flags: 1 | 8, bytes_per_packet: 4, frames_per_packet: 1, bytes_per_frame: 4, channels: 1, bits: 32, reserved: 0 };
    let (tx, rx) = mpsc::channel();
    let mut mic = Mic { queue: null_mut(), rx, tx: Box::into_raw(Box::new(tx)) };
    // SAFETY: `format` and `mic.queue` are valid for the call; `mic` owns the sender the callback gets and disposes the
    // queue before freeing it. The CFString is released after the queue copied the value.
    unsafe {
        check(AudioQueueNewInput(&format, filled, mic.tx.cast(), null(), null(), 0, &mut mic.queue))?;
        if let Some(uid) = uid {
            let s = CFStringCreateWithBytes(null(), uid.as_ptr(), uid.len() as isize, UTF8, 0);
            if s.is_null() {
                return Err("unusable microphone id".into());
            }
            let r = AudioQueueSetProperty(mic.queue, CURRENT_DEVICE, (&raw const s).cast(), size_of_val(&s) as u32);
            CFRelease(s);
            check(r)?;
        }
        for _ in 0..BUFFERS {
            let mut b = null_mut();
            check(AudioQueueAllocateBuffer(mic.queue, BUFFER_BYTES, &mut b))?;
            check(AudioQueueEnqueueBuffer(mic.queue, b, 0, null()))?;
        }
        check(AudioQueueStart(mic.queue, null()))?;
    }
    Ok(Box::new(mic))
}

pub(crate) struct MacOpener;

impl Opener for MacOpener {
    fn open(&self, d: Device) -> Result<Box<dyn Stream>, String> {
        match d {
            Device::Loopback => super::sck::system_sound(),
            Device::Mic => open_input(None),
            Device::Process(_) => Err(NO_PER_APP.into()),
        }
    }

    fn open_mic(&self, id: &str) -> Result<Box<dyn Stream>, String> {
        if !crate::audio::devices::list_inputs()?.iter().any(|d| d.id == id) {
            return Err(format!("no microphone {id}"));
        }
        open_input(Some(id))
    }
}
