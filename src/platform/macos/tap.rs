//! One app's sound through a Core Audio process tap (macOS 14.2 and later), with no driver: a private tap on the
//! stereo mix of the app's processes, read through a private aggregate device that holds nothing but the tap.
//! What plays is not changed (the tap is unmuted). The permission is "System Audio Recording"; without it macOS
//! hands out silence rather than an error, so a recorded refusal is checked first.
use super::pure::{app_root, in_app, stereo, Proc, Resampler};
use crate::audio::capture::Stream;
use crate::meeting::macos::{get, ids, GLOBAL, SYSTEM_OBJECT};
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2::{msg_send, Message};
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString, NSUUID};
use std::ffi::{c_void, CStr};
use std::ptr::{null, null_mut};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::time::{Duration, Instant};

const PROCESS_LIST: u32 = u32::from_be_bytes(*b"prs#");
const PID: u32 = u32::from_be_bytes(*b"ppid");
const TAP_FORMAT: u32 = u32::from_be_bytes(*b"tfmt");
/// How often new processes of the app are looked for (a browser starts its sound helper late).
const LOOK: Duration = Duration::from_secs(1);
const TOO_OLD: &str = "app audio needs macOS 14.2 or later";

/// The head of `AudioStreamBasicDescription`.
#[derive(Clone, Copy, Default)]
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

#[repr(C)]
struct Buffer {
    channels: u32,
    size: u32,
    data: *const f32,
}

#[repr(C)]
struct BufferList {
    count: u32,
    buffers: [Buffer; 1],
}

type IoProc = unsafe extern "C" fn(u32, *const c_void, *const BufferList, *const c_void, *mut c_void, *const c_void, *mut c_void) -> i32;
type CreateTap = unsafe extern "C" fn(*const AnyObject, *mut u32) -> i32;
type DestroyTap = unsafe extern "C" fn(u32) -> i32;
type Responsible = unsafe extern "C" fn(i32) -> i32;
type Preflight = unsafe extern "C" fn(*const c_void, *const c_void) -> i32;

#[link(name = "CoreAudio", kind = "framework")]
extern "C" {
    fn AudioHardwareCreateAggregateDevice(description: *const c_void, device: *mut u32) -> i32;
    fn AudioHardwareDestroyAggregateDevice(device: u32) -> i32;
    fn AudioDeviceCreateIOProcID(device: u32, run: IoProc, client: *mut c_void, id: *mut *mut c_void) -> i32;
    fn AudioDeviceDestroyIOProcID(device: u32, id: *mut c_void) -> i32;
    fn AudioDeviceStart(device: u32, id: *mut c_void) -> i32;
    fn AudioDeviceStop(device: u32, id: *mut c_void) -> i32;
}

extern "C" {
    fn proc_pidinfo(pid: i32, flavor: i32, arg: u64, buffer: *mut c_void, size: i32) -> i32;
    fn proc_pidpath(pid: i32, buffer: *mut c_void, size: u32) -> i32;
}

/// A function that not every macOS has, or that has no header.
///
/// # Safety
/// `F` must be the function pointer type of `name`.
unsafe fn symbol<F: Copy>(library: Option<&CStr>, name: &CStr) -> Option<F> {
    // SAFETY: NUL-terminated names; a found symbol is a function of the caller's type.
    unsafe {
        let handle = match library {
            Some(path) => nix::libc::dlopen(path.as_ptr(), nix::libc::RTLD_LAZY),
            None => nix::libc::RTLD_DEFAULT,
        };
        let found = nix::libc::dlsym(handle, name.as_ptr());
        (!found.is_null()).then(|| std::mem::transmute_copy::<*mut c_void, F>(&found))
    }
}

fn functions() -> Option<(CreateTap, DestroyTap)> {
    // SAFETY: the types of AudioHardwareTapping.h.
    unsafe { Some((symbol(None, c"AudioHardwareCreateProcessTap")?, symbol(None, c"AudioHardwareDestroyProcessTap")?)) }
}

/// Whether this macOS has process taps.
pub(crate) fn available() -> bool {
    functions().is_some()
}

/// Whether the user refused "System Audio Recording". No public call says so; reading it never prompts.
fn refused() -> bool {
    // SAFETY: `TCCAccessPreflight(CFStringRef, CFDictionaryRef)`; 0 allowed, 1 refused, 2 not asked yet.
    let preflight: Option<Preflight> = unsafe { symbol(Some(c"/System/Library/PrivateFrameworks/TCC.framework/TCC"), c"TCCAccessPreflight") };
    let service = NSString::from_str("kTCCServiceAudioCapture");
    // SAFETY: an NSString is a CFString.
    preflight.is_some_and(|f| unsafe { f(Retained::as_ptr(&service).cast(), null()) } == 1)
}

fn look(pid: u32) -> Option<Proc> {
    let pid = i32::try_from(pid).ok()?;
    // `proc_bsdinfo` (PROC_PIDTBSDINFO, 3) is 136 bytes; its fifth u32 is the parent
    let mut info = [0u32; 34];
    let mut path = [0u8; 4096];
    // SAFETY: both buffers are as long as said.
    let (got, len) = unsafe { (proc_pidinfo(pid, 3, 0, info.as_mut_ptr().cast(), 136), proc_pidpath(pid, path.as_mut_ptr().cast(), path.len() as u32)) };
    if got != 136 && len <= 0 {
        return None;
    }
    // SAFETY: `pid_t responsibility_get_pid_responsible_for_pid(pid_t)`, in libSystem.
    let responsible: Option<Responsible> = unsafe { symbol(None, c"responsibility_get_pid_responsible_for_pid") };
    // SAFETY: a plain call.
    let responsible = responsible.map_or(pid, |f| unsafe { f(pid) });
    Some(Proc {
        ppid: info[4],
        responsible: u32::try_from(responsible).unwrap_or(0),
        path: String::from_utf8_lossy(&path[..len.max(0) as usize]).into_owned(),
    })
}

/// The audio process objects of the app `root`, this process never among them.
fn members(root: u32) -> Vec<u32> {
    let all = ids(SYSTEM_OBJECT, PROCESS_LIST, GLOBAL).unwrap_or_default();
    let pid_of = |object| get(object, PID, 0i32).and_then(|p| u32::try_from(p).ok());
    all.into_iter().filter(|&o| pid_of(o).is_some_and(|p| p != std::process::id() && in_app(p, root, look))).collect()
}

fn numbers(objects: &[u32]) -> Retained<NSArray<NSNumber>> {
    let numbers: Vec<_> = objects.iter().map(|&o| NSNumber::new_u32(o)).collect();
    NSArray::from_retained_slice(&numbers)
}

fn dictionary(entries: &[(&str, &AnyObject)]) -> Retained<NSDictionary<NSString, AnyObject>> {
    let keys: Vec<_> = entries.iter().map(|(k, _)| NSString::from_str(k)).collect();
    let keys: Vec<&NSString> = keys.iter().map(|k| &**k).collect();
    let values: Vec<&AnyObject> = entries.iter().map(|(_, v)| *v).collect();
    NSDictionary::from_slices(&keys, &values)
}

fn any<T: Message>(object: &T) -> &AnyObject {
    // SAFETY: every Objective-C object is an AnyObject.
    unsafe { &*(object as *const T).cast() }
}

fn check(what: &str, status: i32) -> Result<(), String> {
    if status == 0 { Ok(()) } else { Err(format!("app audio: {what} failed (CoreAudio error {status})")) }
}

/// Runs on the device's realtime thread.
unsafe extern "C" fn filled(_device: u32, _now: *const c_void, input: *const BufferList, _in_time: *const c_void, _output: *mut c_void, _out_time: *const c_void, client: *mut c_void) -> i32 {
    // SAFETY: `client` is the boxed sender, freed only after the IOProc is destroyed; `input` holds `count` buffers of
    // 32-bit floats (the tap's format) for the duration of the call.
    unsafe {
        if input.is_null() || (*input).count == 0 {
            return 0;
        }
        let tx = &*client.cast::<SyncSender<Vec<f32>>>();
        let b = &(*input).buffers[0];
        if !b.data.is_null() {
            let data = std::slice::from_raw_parts(b.data, b.size as usize / 4);
            // a full queue drops the newest: this thread must never block
            let _ = tx.try_send(stereo(data, b.channels as usize, false));
        }
    }
    0
}

/// A running tap; dropping it takes everything down.
struct Tap {
    root: u32,
    objects: Vec<u32>,
    looked: Instant,
    destroy: DestroyTap,
    tap: u32,
    device: u32,
    proc_id: *mut c_void,
    tx: *mut SyncSender<Vec<f32>>,
    rx: Receiver<Vec<f32>>,
    rate: Resampler,
}

impl Drop for Tap {
    fn drop(&mut self) {
        // SAFETY: the ids are ours (0 / null: never made). Destroying the IOProc ends the callbacks, so `tx` is free
        // to go afterwards, once.
        unsafe {
            if !self.proc_id.is_null() {
                AudioDeviceStop(self.device, self.proc_id);
                AudioDeviceDestroyIOProcID(self.device, self.proc_id);
            }
            if self.device != 0 {
                AudioHardwareDestroyAggregateDevice(self.device);
            }
            if self.tap != 0 {
                (self.destroy)(self.tap);
            }
            drop(Box::from_raw(self.tx));
        }
    }
}

impl Tap {
    /// A running tap on the process objects `objects` of the app `root`.
    fn open(root: u32, objects: Vec<u32>) -> Result<Tap, String> {
        let (create, destroy) = functions().ok_or(TOO_OLD)?;
        let class = AnyClass::get(c"CATapDescription").ok_or(TOO_OLD)?;
        // SAFETY: CATapDescription's initialiser takes an array of process object ids; the setters take a BOOL.
        let description: Retained<AnyObject> = unsafe {
            let d: Option<Retained<AnyObject>> = msg_send![msg_send![class, alloc], initStereoMixdownOfProcesses: &*numbers(&objects)];
            let d = d.ok_or("app audio: no tap description")?;
            let _: () = msg_send![&*d, setPrivate: true];
            d
        };
        // SAFETY: a property of CATapDescription.
        let uuid: Retained<NSUUID> = unsafe { msg_send![&*description, UUID] };
        let tap_uid = uuid.UUIDString();

        let (tx, rx) = mpsc::sync_channel(100);
        let mut tap = Tap { root, objects, looked: Instant::now(), destroy, tap: 0, device: 0, proc_id: null_mut(), tx: Box::into_raw(Box::new(tx)), rx, rate: Resampler::new(48_000.0, 48_000.0) };

        // SAFETY: a valid description; `tap` owns what is made and takes it down, also on an early return. The keys
        // and value types are those of AudioHardware.h (kAudioAggregateDevice*, kAudioSubTap*), and an NSDictionary
        // is a CFDictionary.
        unsafe {
            check("the tap", create(Retained::as_ptr(&description), &mut tap.tap))?;
            let format = get(tap.tap, TAP_FORMAT, Format::default()).ok_or("app audio: the tap has no format")?;
            if format.format_id != u32::from_be_bytes(*b"lpcm") || format.flags & 1 == 0 || format.bits != 32 || format.rate <= 0.0 {
                return Err("app audio: unexpected tap format".into());
            }
            tap.rate = Resampler::new(format.rate, 48_000.0);

            let yes = NSNumber::new_bool(true);
            let sub = dictionary(&[("uid", any(&*tap_uid)), ("drift", any(&*yes))]);
            let taps = NSArray::from_retained_slice(&[sub]);
            let uid = NSString::from_str(&format!("com.bangmaple.recorder-rs.tap.{tap_uid}"));
            let name = NSString::from_str("Recorder app audio");
            let device = dictionary(&[("uid", any(&*uid)), ("name", any(&*name)), ("private", any(&*yes)), ("tapautostart", any(&*yes)), ("taps", any(&*taps))]);
            check("the capture device", AudioHardwareCreateAggregateDevice(Retained::as_ptr(&device).cast(), &mut tap.device))?;
            check("the reader", AudioDeviceCreateIOProcID(tap.device, filled, tap.tx.cast(), &mut tap.proc_id))?;
            check("the start", AudioDeviceStart(tap.device, tap.proc_id))?;
        }
        Ok(tap)
    }

    /// A process of the app that started playing after the tap was made (a browser's sound helper) gets a new tap.
    // ponytail: loses the few ms of the swap; changing the live tap's process list (kAudioTapPropertyDescription)
    // answered '!hog' on macOS 26 (seen over ssh, without the permission; not retried with it)
    fn follow(&mut self) {
        if self.looked.elapsed() < LOOK {
            return;
        }
        self.looked = Instant::now();
        let now = members(self.root);
        if now.iter().all(|o| self.objects.contains(o)) {
            return;
        }
        match Tap::open(self.root, now) {
            Ok(new) => *self = new,
            Err(e) => eprintln!("{e}"),
        }
    }
}

impl Stream for Tap {
    fn read(&mut self) -> Result<Vec<f32>, ()> {
        self.follow();
        match self.rx.recv_timeout(Duration::from_millis(100)) {
            Ok(s) => Ok(self.rate.push(&s)),
            Err(RecvTimeoutError::Timeout) => Ok(Vec::new()),
            Err(RecvTimeoutError::Disconnected) => Err(()),
        }
    }
}

/// The sound of the app `pid` belongs to, as interleaved stereo at 48 kHz.
pub(crate) fn app_sound(pid: u32) -> Result<Box<dyn Stream>, String> {
    if !available() {
        return Err(TOO_OLD.into());
    }
    if refused() {
        return Err("app audio: System Audio Recording is not allowed".into());
    }
    let root = app_root(pid, look);
    let objects = members(root);
    if objects.is_empty() {
        return Err(format!("app audio: process {pid} plays no sound"));
    }
    Ok(Box::new(Tap::open(root, objects)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Child, Command, Stdio};

    /// A tone of `hz`, 48 kHz mono, `seconds` long, as a WAV file.
    fn tone(path: &std::path::Path, hz: f32, seconds: u32) {
        let samples: Vec<u8> = (0..48_000 * seconds).flat_map(|i| (((i as f32 * hz * std::f32::consts::TAU / 48_000.0).sin() * 8000.0) as i16).to_le_bytes()).collect();
        let mut wav = b"RIFF".to_vec();
        wav.extend((36 + samples.len() as u32).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        for v in [16u32, 0x0001_0001, 48_000, 96_000, 0x0010_0002] {
            wav.extend(v.to_le_bytes());
        }
        wav.extend(b"data");
        wav.extend((samples.len() as u32).to_le_bytes());
        wav.extend(samples);
        std::fs::write(path, wav).unwrap();
    }

    /// The strength of `hz` in the left channel.
    fn level(sound: &[f32], hz: f32) -> f32 {
        let w = std::f32::consts::TAU * hz / 48_000.0;
        let (re, im) = sound.chunks(2).enumerate().fold((0.0f32, 0.0f32), |(re, im), (i, f)| (re + f[0] * (w * i as f32).cos(), im + f[0] * (w * i as f32).sin()));
        re.hypot(im) * 2.0 / (sound.len() / 2).max(1) as f32
    }

    struct Ended(Child);
    impl Drop for Ended {
        fn drop(&mut self) {
            // only this test's own children
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// Two processes, two tones, very quiet. The tapped one is a shell whose child plays 440 Hz and, after the tap is
    /// open, a second child that adds 660 Hz (a late helper); the other process plays 1000 Hz throughout.
    #[test]
    #[ignore = "plays quiet tones and needs System Audio Recording: run from Terminal on a Mac"]
    fn only_the_apps_own_sound_is_captured() {
        let dir = std::env::temp_dir().join(format!("recorder-tap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (name, hz, seconds) in [("a.wav", 440.0, 8), ("late.wav", 660.0, 5), ("other.wav", 1000.0, 8)] {
            tone(&dir.join(name), hz, seconds);
        }
        let quiet = |c: &mut Command| Ended(c.current_dir(&dir).stdin(Stdio::null()).spawn().unwrap());
        let _other = quiet(Command::new("/usr/bin/afplay").args(["-v", "0.02", "other.wav"]));
        let app = quiet(Command::new("/bin/sh").args(["-c", "/usr/bin/afplay -v 0.02 a.wav & sleep 2; /usr/bin/afplay -v 0.02 late.wav; wait"]));
        std::thread::sleep(Duration::from_millis(700));

        println!("available {}, refused {}, app members {:?}", available(), refused(), members(app.0.id()));
        let mut stream = app_sound(app.0.id()).expect("the tap opens");
        let start = Instant::now();
        let mut sound = Vec::new();
        while start.elapsed() < Duration::from_secs(5) {
            sound.extend(stream.read().unwrap());
        }
        drop(stream);
        std::fs::remove_dir_all(&dir).unwrap();

        let (app_tone, late, other) = (level(&sound, 440.0), level(&sound, 660.0), level(&sound, 1000.0));
        println!("{} frames in 5 s; 440 Hz {app_tone:.6}, late 660 Hz {late:.6}, other 1000 Hz {other:.6}", sound.len() / 2);
        assert!(app_tone > 0.0005, "no sound of the app: is System Audio Recording allowed?");
        assert!(late > 0.0002, "a process started later is missed");
        assert!(other < app_tone / 100.0, "another process is in the recording");
    }
}
