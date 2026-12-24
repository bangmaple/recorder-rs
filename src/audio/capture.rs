use super::mixer::Mixer;
use crate::settings::AudioSource;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const TICK: Duration = Duration::from_millis(10);
/// Sound queued for a reader that is not reading: one minute (23 MB); beyond it the mixer waits, as without a queue.
const QUEUE: usize = 6000;
pub const FALLBACK_NOTE: &str = "app audio: all system sound (app-only capture unavailable)";
pub const MIC_FALLBACK_NOTE: &str = "Saved microphone not found: using the system default"; // tr
/// `FALLBACK_NOTE` and `MIC_FALLBACK_NOTE` in one.
pub const BOTH_FALLBACK_NOTE: &str = "app audio: all system sound (app-only capture unavailable) · Saved microphone not found: using the system default"; // tr
// wasapi waits on the activation callback with no timeout of its own.
const ACTIVATION_TIMEOUT: Duration = Duration::from_secs(5);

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
    /// Opens the microphone `id` (an `InputDevice::id`), never another one.
    fn open_mic(&self, _id: &str) -> Result<Box<dyn Stream>, String> {
        Err("this system cannot choose a microphone".into())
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
    /// When `stop` was asked: the sound up to then is still written.
    stopped_at: Arc<std::sync::OnceLock<Instant>>,
    threads: Vec<JoinHandle<()>>,
    note: Option<&'static str>,
}

impl AudioPipeline {
    #[allow(clippy::type_complexity, reason = "boxed or Arc callback types, used once each")]
    pub fn start(
        src: AudioSource,
        pid: Option<u32>,
        mic: Option<&str>,
        sink: Box<dyn FnMut(&[f32]) + Send>,
    ) -> Result<AudioPipeline, String> {
        Self::start_with(src, pid, mic, Arc::from(super::real_opener()), ACTIVATION_TIMEOUT, sink)
    }

    pub fn note(&self) -> Option<&'static str> {
        self.note
    }

    #[allow(clippy::type_complexity, reason = "boxed or Arc callback types, used once each")]
    pub(crate) fn start_with(
        src: AudioSource,
        pid: Option<u32>,
        mic: Option<&str>,
        opener: Arc<dyn Opener>,
        activation_timeout: Duration,
        mut sink: Box<dyn FnMut(&[f32]) + Send>,
    ) -> Result<AudioPipeline, String> {
        let devices = plan_devices(src, pid);
        if devices.is_empty() {
            return Err("no audio source".into());
        }
        let mixer = Arc::new(Mutex::new(Mixer::new(devices.len())));
        let mut pipeline = AudioPipeline { stop: Arc::new(AtomicBool::new(false)), stopped_at: Arc::default(), threads: vec![], note: None };

        let (mut app_lost, mut mic_lost) = (false, false);
        for (idx, &dev) in devices.iter().enumerate() {
            let id = mic.filter(|_| dev == Device::Mic);
            let mut r = pipeline.spawn_capture(dev, id, idx, &opener, &mixer, activation_timeout);
            if r.is_err() && matches!(dev, Device::Process(_)) {
                // A pid that dies mid-recording just goes silent: no mid-stream fallback (Task 7/8 may surface it).
                app_lost = true;
                r = pipeline.spawn_capture(Device::Loopback, None, idx, &opener, &mixer, activation_timeout);
            }
            if r.is_err() && id.is_some() {
                mic_lost = true;
                r = pipeline.spawn_capture(Device::Mic, None, idx, &opener, &mixer, activation_timeout);
            }
            r?;
        }
        pipeline.note = match (app_lost, mic_lost) {
            (true, true) => Some(BOTH_FALLBACK_NOTE),
            (true, false) => Some(FALLBACK_NOTE),
            (false, true) => Some(MIC_FALLBACK_NOTE),
            (false, false) => None,
        };

        // The sink (ffmpeg's pipe) blocks while ffmpeg reads in bursts: an encoder holding frames back on a slow capture
        // stalls it for seconds. The mixer keeps its pace and queues, so the capture buffers never overflow; the writer
        // empties the queue, at stop too. A wedged ffmpeg is killed by the stop watchdog, which fails the pending write.
        let (tx, rx) = mpsc::sync_channel::<[f32; super::mixer::TICK_SAMPLES]>(QUEUE);
        let (stop, stopped_at) = (pipeline.stop.clone(), pipeline.stopped_at.clone());
        let handle = thread::Builder::new()
            .name("audio-mixer".into())
            .spawn(move || {
                let start = Instant::now();
                let mut n: u32 = 1;
                loop {
                    let deadline = start + TICK * n;
                    // Every tick due before the stop is written: `-shortest` cuts missing sound off the video too.
                    if stop.load(Ordering::Acquire) && stopped_at.get().is_none_or(|at| deadline > *at) {
                        break;
                    }
                    let now = Instant::now();
                    if deadline > now {
                        thread::sleep(deadline - now);
                        continue;
                    }
                    let tick = match mixer.lock() {
                        Ok(mut m) => m.tick(),
                        Err(_) => break,
                    };
                    let (l, r) = super::meter::peaks(&tick);
                    super::meter::METER.update(l, r);
                    if tx.send(tick).is_err() {
                        break;
                    }
                    n += 1;
                }
            })
            .map_err(|e| format!("cannot spawn audio mixer thread: {e}"))?;
        pipeline.threads.push(handle);
        // joined after the mixer: its exit closes the channel, which ends this loop once the queue is written
        let writer = thread::Builder::new()
            .name("audio-writer".into())
            .spawn(move || rx.iter().for_each(|tick| sink(&tick)))
            .map_err(|e| format!("cannot spawn audio writer thread: {e}"))?;
        pipeline.threads.push(writer);
        Ok(pipeline)
    }

    fn spawn_capture(
        &mut self,
        dev: Device,
        mic: Option<&str>,
        idx: usize,
        opener: &Arc<dyn Opener>,
        mixer: &Arc<Mutex<Mixer>>,
        activation_timeout: Duration,
    ) -> Result<(), String> {
        let (ready_tx, ready_rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let mic = mic.map(str::to_string);
        let (stop, mixer, opener, c) = (self.stop.clone(), mixer.clone(), opener.clone(), cancel.clone());
        let handle = thread::Builder::new()
            .name("audio-capture".into())
            .spawn(move || capture_thread(dev, mic, idx, opener, mixer, stop, c, ready_tx))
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
        let _ = self.stopped_at.set(Instant::now());
        self.stop.store(true, Ordering::Release);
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

#[allow(clippy::too_many_arguments)]
fn capture_thread(
    dev: Device,
    mic: Option<String>,
    idx: usize,
    opener: Arc<dyn Opener>,
    mixer: Arc<Mutex<Mixer>>,
    stop: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
    ready: mpsc::Sender<Result<(), String>>,
) {
    let opened = match &mic {
        Some(id) => opener.open_mic(id),
        None => opener.open(dev),
    };
    match opened {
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

#[cfg(test)]
mod tests {
    use super::*;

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
        let r = AudioPipeline::start_with(src, pid, None, f.clone(), ACTIVATION_TIMEOUT, Box::new(|_| {}));
        let opened = f.opened.lock().unwrap().clone();
        (r, opened)
    }

    #[test]
    fn plan_devices_matrix() {
        use AudioSource::{Both, Mic, None as Off, System};
        let (l, m) = (Device::Loopback, Device::Mic);
        let cases: [(AudioSource, Option<u32>, Vec<Device>); 8] = [
            (Off, None, vec![]),
            (Off, Some(9), vec![]),
            (System, None, vec![l]),
            (System, Some(9), vec![Device::Process(9)]),
            (Mic, None, vec![m]),
            (Mic, Some(9), vec![m]),
            (Both, None, vec![l, m]),
            (Both, Some(9), vec![Device::Process(9), m]),
        ];
        for (src, pid, want) in cases {
            assert_eq!(plan_devices(src, pid), want, "{src:?} {pid:?}");
        }
    }

    #[test]
    fn unsupported_opener_reports_a_reason() {
        let o = super::super::unsupported::UnsupportedOpener;
        for d in [Device::Loopback, Device::Mic, Device::Process(1)] {
            let e = o.open(d).err().expect("must not open");
            assert_eq!(e, super::super::unsupported::NO_AUDIO_BACKEND);
        }
        assert_eq!(super::super::unsupported::NO_AUDIO_BACKEND, "No sound capture backend on this system");
        let r = AudioPipeline::start_with(
            AudioSource::Both,
            None,
            None,
            Arc::new(super::super::unsupported::UnsupportedOpener),
            ACTIVATION_TIMEOUT,
            Box::new(|_| {}),
        );
        assert_eq!(r.err().as_deref(), Some(super::super::unsupported::NO_AUDIO_BACKEND));
    }

    struct Tone(f32);
    impl Stream for Tone {
        fn read(&mut self) -> Result<Vec<f32>, ()> {
            thread::sleep(Duration::from_millis(5));
            Ok(vec![self.0; 960])
        }
    }
    struct TwoTones;
    impl Opener for TwoTones {
        fn open(&self, d: Device) -> Result<Box<dyn Stream>, String> {
            Ok(Box::new(Tone(if d == Device::Mic { 0.25 } else { 0.5 })))
        }
    }

    #[test]
    fn pipeline_with_fake_opener_mixes_two_sources() {
        let peak = Arc::new(Mutex::new(0.0f32));
        let p2 = peak.clone();
        let sink = Box::new(move |s: &[f32]| {
            let m = s.iter().fold(0.0f32, |a, b| a.max(b.abs()));
            let mut g = p2.lock().unwrap();
            *g = g.max(m);
        });
        let p = AudioPipeline::start_with(AudioSource::Both, None, None, Arc::new(TwoTones), ACTIVATION_TIMEOUT, sink).unwrap();
        thread::sleep(Duration::from_millis(400));
        p.stop();
        let got = *peak.lock().unwrap();
        assert!((got - 0.75).abs() < 1e-4, "both sources must sum to 0.75, got {got}");
    }

    /// Delivers sound at the real 48 kHz stereo rate, as a device does.
    struct Live(Instant, usize);
    impl Stream for Live {
        fn read(&mut self) -> Result<Vec<f32>, ()> {
            thread::sleep(Duration::from_millis(10));
            let due = (self.0.elapsed().as_secs_f64() * 48_000.0) as usize * 2;
            let n = due - self.1;
            self.1 = due;
            Ok(vec![0.5; n])
        }
    }
    struct LiveOpener;
    impl Opener for LiveOpener {
        fn open(&self, _: Device) -> Result<Box<dyn Stream>, String> {
            Ok(Box::new(Live(Instant::now(), 0)))
        }
    }

    /// ffmpeg reads its sound pipe in bursts (an encoder holding frames back on slow capture): a reader stalled for
    /// longer than the mixer's buffer must not lose sound.
    #[test]
    fn a_stalled_reader_loses_no_sound() {
        let heard = Arc::new(Mutex::new(0usize));
        let h2 = heard.clone();
        let mut stall = Some(Duration::from_millis(3000));
        let sink = Box::new(move |s: &[f32]| {
            if let Some(t) = stall.take() {
                thread::sleep(t);
            }
            *h2.lock().unwrap() += s.iter().filter(|x| **x != 0.0).count();
        });
        let t = Instant::now();
        let p = AudioPipeline::start_with(AudioSource::System, None, None, Arc::new(LiveOpener), ACTIVATION_TIMEOUT, sink).unwrap();
        thread::sleep(Duration::from_millis(3200));
        let ran = t.elapsed().as_secs_f64();
        p.stop();
        let secs = *heard.lock().unwrap() as f64 / 96_000.0;
        assert!(secs > ran - 0.2, "ran {ran:.2} s, kept {secs:.2} s");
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

    /// Knows one saved microphone, "usb"; app capture fails.
    #[derive(Default)]
    struct Saved(Mutex<Vec<String>>);
    impl Opener for Saved {
        fn open(&self, d: Device) -> Result<Box<dyn Stream>, String> {
            self.0.lock().unwrap().push(format!("{d:?}"));
            if matches!(d, Device::Process(_)) { Err("no".into()) } else { Ok(Box::new(Silent)) }
        }
        fn open_mic(&self, id: &str) -> Result<Box<dyn Stream>, String> {
            self.0.lock().unwrap().push(id.to_string());
            if id == "usb" { Ok(Box::new(Silent)) } else { Err("gone".into()) }
        }
    }
    fn run_saved(src: AudioSource, pid: Option<u32>, mic: Option<&str>) -> (Option<&'static str>, Vec<String>) {
        let f = Arc::new(Saved::default());
        let p = AudioPipeline::start_with(src, pid, mic, f.clone(), ACTIVATION_TIMEOUT, Box::new(|_| {})).unwrap();
        let note = p.note();
        p.stop();
        let opened = f.0.lock().unwrap().clone();
        (note, opened)
    }

    #[test]
    fn the_saved_mic_is_opened() {
        assert_eq!(run_saved(AudioSource::Both, None, Some("usb")), (None, vec!["Loopback".to_string(), "usb".to_string()]));
    }

    #[test]
    fn a_missing_mic_falls_back_and_says_so() {
        assert_eq!(run_saved(AudioSource::Mic, None, Some("old")), (Some(MIC_FALLBACK_NOTE), vec!["old".to_string(), "Mic".to_string()]));
    }

    #[test]
    fn no_choice_opens_the_default_silently() {
        assert_eq!(run_saved(AudioSource::Mic, None, None), (None, vec!["Mic".to_string()]));
    }

    #[test]
    fn both_fallbacks_are_reported() {
        let (note, _) = run_saved(AudioSource::Both, Some(7), Some("old"));
        assert_eq!(note, Some(BOTH_FALLBACK_NOTE));
        assert!(BOTH_FALLBACK_NOTE.contains(FALLBACK_NOTE) && BOTH_FALLBACK_NOTE.contains(MIC_FALLBACK_NOTE));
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
            let p = AudioPipeline::start_with(AudioSource::System, Some(7), None, f.clone(), Duration::from_millis(50), sink)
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
    fn sound_owed_to_a_slow_reader_is_written_at_stop() {
        let calls = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let n = calls.clone();
        // the reader (ffmpeg behind real time) holds the first write for half a second
        let sink = Box::new(move |_: &[f32]| {
            if n.fetch_add(1, Ordering::SeqCst) == 0 {
                thread::sleep(Duration::from_millis(500));
            }
        });
        let f = Arc::new(Fake { fail: vec![], opened: Mutex::new(vec![]), slow_process: None });
        let p = AudioPipeline::start_with(AudioSource::System, None, None, f, ACTIVATION_TIMEOUT, sink).unwrap();
        thread::sleep(Duration::from_millis(300));
        p.stop(); // while the writer is still blocked
        let got = calls.load(Ordering::SeqCst);
        assert!((27..=40).contains(&got), "300 ms of sound are 30 ticks, {got} written");
    }
}
