//! Live level of one microphone for the picker and first-run setup. It captures only while a `MicPreview`
//! is alive, and keeps its own meter so the recording's bars never see it.

use super::capture::{Device, Opener};
use super::meter::{peaks, Meter};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::thread;

const STOPPED: &str = "The microphone preview stopped"; // tr

/// What a level bar reads.
pub trait Level {
    /// Peak (0..=1) since the last call.
    fn level(&self) -> f32;
    /// Why there is no sound, in English (`tr` it).
    fn error(&self) -> Option<String>;
    /// The chosen microphone could not be opened; this is the system default.
    fn fell_back(&self) -> bool;
}

#[derive(Default)]
struct Shared {
    stop: AtomicBool,
    fell_back: AtomicBool,
    meter: Meter,
    error: Mutex<Option<String>>,
}

impl Shared {
    fn fail(&self, e: String) {
        if let Ok(mut slot) = self.error.lock() {
            *slot = Some(e);
        }
    }
}

/// Dropping it stops the capture.
pub struct MicPreview(Arc<Shared>);

impl MicPreview {
    /// Returns at once: the device opens on the preview's own thread.
    pub fn start(mic: Option<String>) -> MicPreview {
        Self::start_with(mic, Arc::from(super::real_opener()))
    }

    fn start_with(mic: Option<String>, opener: Arc<dyn Opener>) -> MicPreview {
        let shared = Arc::new(Shared::default());
        let s = shared.clone();
        let spawned = thread::Builder::new().name("mic-preview".into()).spawn(move || capture(mic, &*opener, &s));
        if let Err(e) = spawned {
            shared.fail(format!("cannot spawn audio capture thread: {e}"));
        }
        MicPreview(shared)
    }
}

fn capture(mic: Option<String>, opener: &dyn Opener, shared: &Shared) {
    let chosen = mic.and_then(|id| opener.open_mic(&id).map_err(|_| shared.fell_back.store(true, Relaxed)).ok());
    if shared.stop.load(Relaxed) {
        return;
    }
    let mut stream = match chosen.map_or_else(|| opener.open(Device::Mic), Ok) {
        Ok(s) => s,
        Err(e) => {
            // nothing is being previewed, so nothing was fallen back to
            shared.fell_back.store(false, Relaxed);
            return shared.fail(e);
        }
    };
    while !shared.stop.load(Relaxed) {
        let Ok(samples) = stream.read() else { return shared.fail(STOPPED.into()) };
        let (l, r) = peaks(&samples);
        shared.meter.update(l, r);
    }
}

impl Level for MicPreview {
    fn level(&self) -> f32 {
        let (l, r) = self.0.meter.take();
        l.max(r)
    }

    fn error(&self) -> Option<String> {
        self.0.error.lock().ok().and_then(|e| e.clone())
    }

    fn fell_back(&self) -> bool {
        self.0.fell_back.load(Relaxed)
    }
}

/// The worker is not joined: a device that is slow to open must not hold the UI.
impl Drop for MicPreview {
    fn drop(&mut self) {
        self.0.stop.store(true, Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::capture::{Device, Opener, Stream};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{mpsc, Arc, Mutex};
    use std::thread;
    use std::time::{Duration, Instant};

    /// Each read delivers the next queued block, then silence.
    struct Fed(mpsc::Receiver<Vec<f32>>, Arc<AtomicBool>);
    impl Stream for Fed {
        fn read(&mut self) -> Result<Vec<f32>, ()> {
            match self.0.recv_timeout(Duration::from_millis(5)) {
                Ok(s) => Ok(s),
                Err(mpsc::RecvTimeoutError::Timeout) => Ok(vec![]),
                Err(mpsc::RecvTimeoutError::Disconnected) => Err(()),
            }
        }
    }
    impl Drop for Fed {
        fn drop(&mut self) {
            self.1.store(true, Ordering::SeqCst);
        }
    }

    /// One default microphone and no other; `opened` is the stream it hands out.
    struct Fake {
        opened: Mutex<Option<Fed>>,
        closed: Arc<AtomicBool>,
    }
    impl Opener for Fake {
        fn open(&self, d: Device) -> Result<Box<dyn Stream>, String> {
            assert_eq!(d, Device::Mic);
            match self.opened.lock().unwrap().take() {
                Some(s) => Ok(Box::new(s)),
                None => Err("no microphone found".into()),
            }
        }
    }
    fn fake() -> (Arc<Fake>, mpsc::Sender<Vec<f32>>) {
        let (tx, rx) = mpsc::channel();
        let closed = Arc::new(AtomicBool::new(false));
        (Arc::new(Fake { opened: Mutex::new(Some(Fed(rx, closed.clone()))), closed }), tx)
    }
    fn wait(what: &str, mut done: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_millis(500);
        while !done() {
            assert!(Instant::now() < end, "{what}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn level_is_the_peak_since_the_last_read() {
        let (f, tx) = fake();
        let p = MicPreview::start_with(None, f);
        tx.send(vec![0.1, -0.2]).unwrap();
        tx.send(vec![-0.6, 0.3]).unwrap();
        tx.send(vec![0.2, 0.2]).unwrap();
        thread::sleep(Duration::from_millis(100));
        assert_eq!(p.level(), 0.6);
        assert_eq!(p.level(), 0.0);
        assert_eq!((p.error(), p.fell_back()), (None, false));
    }

    #[test]
    fn drop_closes_the_stream() {
        let (f, _tx) = fake();
        let p = MicPreview::start_with(None, f.clone());
        wait("never opened", || f.opened.lock().unwrap().is_none());
        drop(p);
        wait("still capturing", || f.closed.load(Ordering::SeqCst));
    }

    #[test]
    fn an_open_error_is_reported() {
        let (f, _tx) = fake();
        f.opened.lock().unwrap().take();
        let p = MicPreview::start_with(Some("old".into()), f);
        wait("no error", || p.error().is_some());
        assert_eq!(p.error().as_deref(), Some("no microphone found"));
        assert!(!p.fell_back());
    }

    #[test]
    fn a_stream_that_ends_is_reported() {
        let (f, tx) = fake();
        let p = MicPreview::start_with(None, f);
        drop(tx);
        wait("no error", || p.error().is_some());
        assert_eq!(p.error().as_deref(), Some(STOPPED));
    }

    #[test]
    fn a_missing_device_previews_the_default_and_says_so() {
        let (f, tx) = fake();
        let p = MicPreview::start_with(Some("old".into()), f);
        wait("no fallback", || p.fell_back());
        tx.send(vec![0.5, 0.5]).unwrap();
        wait("no level", || p.level() == 0.5);
        assert_eq!(p.error(), None);
    }

    #[test]
    fn the_recording_meter_is_untouched() {
        let (f, tx) = fake();
        let p = MicPreview::start_with(None, f);
        tx.send(vec![0.123, 0.123]).unwrap();
        wait("no level", || p.level() == 0.123);
        // other tests record at the same time, so look for this preview's own value
        assert_ne!(crate::audio::meter::METER.take(), (0.123, 0.123));
    }
}
