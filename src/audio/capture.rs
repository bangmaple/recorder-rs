use super::mixer::Mixer;
use crate::settings::AudioSource;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use wasapi::{
    initialize_mta, AudioClient, Direction, SampleType, StreamMode, WaveFormat,
};

const TICK: Duration = Duration::from_millis(10);
const EVENT_TIMEOUT_MS: u32 = 100;
pub const FALLBACK_NOTE: &str = "app audio: all system sound (app-only capture unavailable)";
// Fixed because get_device_period is not implemented for process loopback clients.
// wasapi waits on the activation callback with no timeout of its own.
const ACTIVATION_TIMEOUT: Duration = Duration::from_secs(5);
const PROCESS_BUFFER_HNS: i64 = 200_000;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Device {
    Loopback,
    Mic,
    Process(u32),
}

/// One open capture device; `read` waits briefly and returns the samples that arrived (empty on timeout).
pub(crate) trait Stream {
    fn read(&mut self) -> Result<Vec<f32>, ()>;
}

pub(crate) trait Opener: Send + Sync {
    fn open(&self, d: Device) -> Result<Box<dyn Stream>, String>;
}

struct WasapiOpener;

impl Opener for WasapiOpener {
    fn open(&self, d: Device) -> Result<Box<dyn Stream>, String> {
        open(d).map(|s| Box::new(s) as Box<dyn Stream>)
    }
}

pub(crate) fn plan_devices(src: AudioSource, pid: Option<u32>) -> Vec<Device> {
    // The pid only replaces the loopback slot, never the mic. With app-only loopback the user's own voice
    // is not in it (it comes from the mic), and the meeting app is never captured twice.
    let loop_dev = pid.map_or(Device::Loopback, Device::Process);
    match src {
        AudioSource::None => vec![],
        AudioSource::System => vec![loop_dev],
        AudioSource::Mic => vec![Device::Mic],
        AudioSource::Both => vec![loop_dev, Device::Mic],
    }
}

pub struct AudioPipeline {
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
    note: Option<&'static str>,
}

impl AudioPipeline {
    pub fn start(
        src: AudioSource,
        pid: Option<u32>,
        sink: Box<dyn FnMut(&[f32]) + Send>,
    ) -> Result<AudioPipeline, String> {
        Self::start_with(src, pid, Arc::new(WasapiOpener), ACTIVATION_TIMEOUT, sink)
    }

    pub fn note(&self) -> Option<&'static str> {
        self.note
    }

    pub(crate) fn start_with(
        src: AudioSource,
        pid: Option<u32>,
        opener: Arc<dyn Opener>,
        activation_timeout: Duration,
        mut sink: Box<dyn FnMut(&[f32]) + Send>,
    ) -> Result<AudioPipeline, String> {
        let devices = plan_devices(src, pid);
        if devices.is_empty() {
            return Err("no audio source".into());
        }
        let mixer = Arc::new(Mutex::new(Mixer::new(devices.len())));
        let mut pipeline = AudioPipeline { stop: Arc::new(AtomicBool::new(false)), threads: vec![], note: None };

        for (idx, &dev) in devices.iter().enumerate() {
            let mut r = pipeline.spawn_capture(dev, idx, &opener, &mixer, activation_timeout);
            if r.is_err() && matches!(dev, Device::Process(_)) {
                // A pid that dies mid-recording just goes silent: no mid-stream fallback (Task 7/8 may surface it).
                pipeline.note = Some(FALLBACK_NOTE);
                r = pipeline.spawn_capture(Device::Loopback, idx, &opener, &mixer, activation_timeout);
            }
            r?;
        }

        let stop = pipeline.stop.clone();
        let handle = thread::Builder::new()
            .name("audio-mixer".into())
            .spawn(move || {
                let start = Instant::now();
                let mut n: u32 = 1;
                while !stop.load(Ordering::Relaxed) {
                    let deadline = start + TICK * n;
                    let now = Instant::now();
                    if deadline > now {
                        thread::sleep(deadline - now);
                        if stop.load(Ordering::Relaxed) {
                            break;
                        }
                    }
                    let tick = match mixer.lock() {
                        Ok(mut m) => m.tick(),
                        Err(_) => break,
                    };
                    let (l, r) = super::meter::peaks(&tick);
                    super::meter::METER.update(l, r);
                    sink(&tick);
                    n += 1;
                }
            })
            .map_err(|e| format!("cannot spawn audio mixer thread: {e}"))?;
        pipeline.threads.push(handle);
        Ok(pipeline)
    }

    fn spawn_capture(
        &mut self,
        dev: Device,
        idx: usize,
        opener: &Arc<dyn Opener>,
        mixer: &Arc<Mutex<Mixer>>,
        activation_timeout: Duration,
    ) -> Result<(), String> {
        let (ready_tx, ready_rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let (stop, mixer, opener, c) = (self.stop.clone(), mixer.clone(), opener.clone(), cancel.clone());
        let handle = thread::Builder::new()
            .name("audio-capture".into())
            .spawn(move || capture_thread(dev, idx, opener, mixer, stop, c, ready_tx))
            .map_err(|e| format!("cannot spawn audio capture thread: {e}"))?;
        // Only process activation can hang. On timeout the thread is detached (not joined, it may never
        // return) and cancelled: if the open ever completes, the stream is dropped without capturing.
        let got = if matches!(dev, Device::Process(_)) {
            ready_rx.recv_timeout(activation_timeout).map_err(|e| e == mpsc::RecvTimeoutError::Timeout)
        } else {
            ready_rx.recv().map_err(|_| false)
        };
        match got {
            Ok(r) => {
                self.threads.push(handle);
                r
            }
            Err(true) => {
                cancel.store(true, Ordering::Relaxed);
                Err("app audio activation timed out".into())
            }
            Err(false) => {
                self.threads.push(handle);
                Err("audio capture thread died during startup".into())
            }
        }
    }

    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

impl Drop for AudioPipeline {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn capture_thread(
    dev: Device,
    idx: usize,
    opener: Arc<dyn Opener>,
    mixer: Arc<Mutex<Mixer>>,
    stop: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
    ready: mpsc::Sender<Result<(), String>>,
) {
    match opener.open(dev) {
        Ok(mut stream) => {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let _ = ready.send(Ok(()));
            while !stop.load(Ordering::Relaxed) {
                let Ok(samples) = stream.read() else { return };
                if samples.is_empty() {
                    continue;
                }
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                if let Ok(mut m) = mixer.lock() {
                    m.push(idx, &samples);
                }
            }
        }
        Err(e) => {
            let _ = ready.send(Err(e));
        }
    }
}

struct WasapiStream {
    client: AudioClient,
    event: wasapi::Handle,
    capture: wasapi::AudioCaptureClient,
    queue: VecDeque<u8>,
}

impl Stream for WasapiStream {
    fn read(&mut self) -> Result<Vec<f32>, ()> {
        // Loopback delivers no events while the render device is silent; a timeout is normal.
        let _ = self.event.wait_for_event(EVENT_TIMEOUT_MS);
        while matches!(self.capture.get_next_packet_size(), Ok(Some(n)) if n > 0) {
            self.capture.read_from_device_to_deque(&mut self.queue).map_err(|_| ())?;
        }
        let samples = bytes_to_samples(self.queue.make_contiguous());
        self.queue.clear();
        Ok(samples)
    }
}

impl Drop for WasapiStream {
    fn drop(&mut self) {
        let _ = self.client.stop_stream();
    }
}

fn open(dev: Device) -> Result<WasapiStream, String> {
    initialize_mta().ok().map_err(|e| format!("COM initialization failed: {e}"))?;
    let format = WaveFormat::new(32, 32, &SampleType::Float, 48_000, 2, None);
    let (client, what) = match dev {
        Device::Process(pid) => {
            let mut c = AudioClient::new_application_loopback_client(pid, true)
                .map_err(|e| format!("app audio activation failed: {e}"))?;
            let mode = StreamMode::EventsShared { autoconvert: true, buffer_duration_hns: PROCESS_BUFFER_HNS };
            c.initialize_client(&format, &Direction::Capture, &mode)
                .map_err(|e| format!("app audio initialization failed: {e}"))?;
            (c, "app audio")
        }
        Device::Loopback | Device::Mic => {
            let enumerator = wasapi::DeviceEnumerator::new()
                .map_err(|e| format!("audio device enumerator failed: {e}"))?;
            let (direction, what) = if dev == Device::Mic {
                (Direction::Capture, "microphone")
            } else {
                (Direction::Render, "system audio device")
            };
            let device = enumerator.get_default_device(&direction).map_err(|e| match dev {
                Device::Mic => "no microphone found".to_string(),
                _ => format!("no {what} found: {e}"),
            })?;
            let mut c = device
                .get_iaudioclient()
                .map_err(|e| format!("{what} audio client failed: {e}"))?;
            let (_, min_period) = c
                .get_device_period()
                .map_err(|e| format!("{what} period query failed: {e}"))?;
            let mode = StreamMode::EventsShared { autoconvert: true, buffer_duration_hns: min_period };
            c.initialize_client(&format, &Direction::Capture, &mode)
                .map_err(|e| format!("{what} initialization failed: {e}"))?;
            (c, what)
        }
    };
    let event = client
        .set_get_eventhandle()
        .map_err(|e| format!("{what} event handle failed: {e}"))?;
    let capture = client
        .get_audiocaptureclient()
        .map_err(|e| format!("{what} capture client failed: {e}"))?;
    client.start_stream().map_err(|e| format!("{what} start failed: {e}"))?;
    Ok(WasapiStream { client, event, capture, queue: VecDeque::new() })
}

fn bytes_to_samples(bytes: &[u8]) -> Vec<f32> {
    bytes
        .chunks_exact(4)
        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .map(|s| if s.is_finite() { s } else { 0.0 })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_finite_samples_become_zero() {
        let mut bytes = Vec::new();
        for s in [0.5f32, f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.25] {
            bytes.extend(s.to_le_bytes());
        }
        bytes.push(0xFF); // trailing partial sample ignored
        assert_eq!(bytes_to_samples(&bytes), [0.5, 0.0, 0.0, 0.0, -0.25]);
    }

    struct Fake {
        fail: Vec<Device>,
        opened: Mutex<Vec<Device>>,
        slow_process: Option<Duration>,
    }
    struct Loud;
    impl Stream for Loud {
        fn read(&mut self) -> Result<Vec<f32>, ()> {
            thread::sleep(Duration::from_millis(5));
            Ok(vec![1.0; 960])
        }
    }
    struct Silent;
    impl Stream for Silent {
        fn read(&mut self) -> Result<Vec<f32>, ()> {
            thread::sleep(Duration::from_millis(5));
            Ok(vec![])
        }
    }
    impl Opener for Fake {
        fn open(&self, d: Device) -> Result<Box<dyn Stream>, String> {
            self.opened.lock().unwrap().push(d);
            if let (Device::Process(_), Some(t)) = (d, self.slow_process) {
                thread::sleep(t);
                return Ok(Box::new(Loud));
            }
            if self.fail.iter().any(|f| std::mem::discriminant(f) == std::mem::discriminant(&d)) {
                Err("no".into())
            } else {
                Ok(Box::new(Silent))
            }
        }
    }
    fn run(src: AudioSource, pid: Option<u32>, fail: Vec<Device>) -> (Result<AudioPipeline, String>, Vec<Device>) {
        let f = Arc::new(Fake { fail, opened: Mutex::new(vec![]), slow_process: None });
        let r = AudioPipeline::start_with(src, pid, f.clone(), ACTIVATION_TIMEOUT, Box::new(|_| {}));
        let opened = f.opened.lock().unwrap().clone();
        (r, opened)
    }

    #[test]
    fn plan_devices_cases() {
        use AudioSource::{Both, Mic, System};
        assert_eq!(plan_devices(System, Some(7)), [Device::Process(7)]);
        assert_eq!(plan_devices(Both, Some(7)), [Device::Process(7), Device::Mic]);
        assert_eq!(plan_devices(Mic, Some(7)), [Device::Mic]);
        assert_eq!(plan_devices(System, None), [Device::Loopback]);
        assert_eq!(plan_devices(Both, None), [Device::Loopback, Device::Mic]);
        assert!(plan_devices(AudioSource::None, Some(7)).is_empty());
    }

    #[test]
    fn process_open_failure_falls_back_to_loopback_with_note() {
        let (r, opened) = run(AudioSource::Both, Some(7), vec![Device::Process(0)]);
        let p = r.unwrap();
        assert_eq!(p.note(), Some(FALLBACK_NOTE));
        assert_eq!(opened, [Device::Process(7), Device::Loopback, Device::Mic]);
        p.stop();
    }

    #[test]
    fn process_success_has_no_note_and_manual_path_is_unchanged() {
        let (r, opened) = run(AudioSource::System, Some(7), vec![]);
        let p = r.unwrap();
        assert_eq!((p.note(), opened), (None, vec![Device::Process(7)]));
        p.stop();
        let (r, opened) = run(AudioSource::Both, None, vec![]);
        let p = r.unwrap();
        assert_eq!((p.note(), opened), (None, vec![Device::Loopback, Device::Mic]));
        p.stop();
    }

    #[test]
    fn mic_failure_is_still_an_error() {
        let (r, _) = run(AudioSource::Both, Some(7), vec![Device::Mic]);
        assert!(r.is_err());
        let (r, _) = run(AudioSource::None, None, vec![]);
        assert!(r.is_err());
    }

    #[test]
    fn hung_process_activation_times_out_to_loopback_and_a_late_stream_never_captures() {
        let (done_tx, done_rx) = mpsc::channel();
        thread::spawn(move || {
            let f = Arc::new(Fake {
                fail: vec![],
                opened: Mutex::new(vec![]),
                slow_process: Some(Duration::from_millis(400)),
            });
            let peak = Arc::new(Mutex::new(0.0f32));
            let p2 = peak.clone();
            let sink = Box::new(move |s: &[f32]| {
                let m = s.iter().fold(0.0f32, |a, b| a.max(b.abs()));
                let mut g = p2.lock().unwrap();
                *g = g.max(m);
            });
            let p = AudioPipeline::start_with(AudioSource::System, Some(7), f.clone(), Duration::from_millis(50), sink)
                .unwrap();
            thread::sleep(Duration::from_millis(700)); // the late open completes meanwhile
            let note = p.note();
            p.stop();
            let opened = f.opened.lock().unwrap().clone();
            let _ = done_tx.send((note, opened, *peak.lock().unwrap()));
        });
        let (note, opened, peak) = done_rx.recv_timeout(Duration::from_secs(10)).expect("start hung");
        assert_eq!(note, Some(FALLBACK_NOTE));
        assert_eq!(opened, [Device::Process(7), Device::Loopback]);
        assert_eq!(peak, 0.0, "late app stream leaked samples");
    }

    #[test]
    fn bogus_pids_fail_or_open_without_hanging() {
        for pid in [0u32, u32::MAX - 3] {
            let (tx, rx) = mpsc::channel();
            thread::spawn(move || {
                let _ = tx.send(open(Device::Process(pid)).map(|_| ()));
            });
            // Err or Ok are both fine; a hang or panic (dropped sender) is not.
            let _ = rx.recv_timeout(Duration::from_secs(20)).expect("activation hung or panicked");
        }
    }
}
