mod capture;
pub use capture::primary_size;
mod writer;

use super::Recorder;
use crate::audio::capture::AudioPipeline;
use crate::settings::{AudioSource, Codec, Settings};
use capture::Capture;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::Win32::Media::MediaFoundation::{MFShutdown, MFStartup, MFSTARTUP_FULL, MF_VERSION};
use windows::Win32::Media::{timeBeginPeriod, timeEndPeriod};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
use writer::{Format, Writer};

const STOP_TIMEOUT: Duration = Duration::from_secs(10);

pub struct NativeRecorder {
    stop: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    done: mpsc::Receiver<Result<(), String>>,
    thread: JoinHandle<()>,
    info: String,
}

fn info_text(codec: Codec, fps: u32) -> String {
    match codec {
        // MF's FMPEG4 sink rejects HEVC, so a killed native-HEVC file has no moov.
        Codec::Hevc => format!("native · HEVC (hardware) · {fps} fps · native HEVC is not crash-safe"),
        Codec::H264 => format!("native · H.264 (hardware) · {fps} fps"),
        // `route` sends AV1 to ffmpeg
        Codec::Av1 => format!("native · AV1 · {fps} fps"),
    }
}

pub fn start_native(s: &Settings, out: &Path) -> Result<NativeRecorder, String> {
    let stop = Arc::new(AtomicBool::new(false));
    let (ready_tx, ready_rx) = mpsc::channel();
    let (done_tx, done) = mpsc::channel();
    let info = info_text(s.codec, s.fps);
    let paused = Arc::new(AtomicBool::new(false));
    let (s, out, flag, p2) = (s.clone(), out.to_path_buf(), stop.clone(), paused.clone());
    let thread = std::thread::Builder::new()
        .name("native-recorder".into())
        .spawn(move || {
            let r = run(&s, &out, &flag, &p2, &ready_tx);
            if let Err(e) = &r {
                let _ = ready_tx.send(Err(e.clone()));
            }
            let _ = done_tx.send(r);
        })
        .map_err(|e| format!("cannot spawn native recorder thread: {e}"))?;
    match ready_rx.recv() {
        Ok(Ok(note)) => Ok(NativeRecorder { stop, paused, done, thread, info: crate::engine::ffmpeg::with_note(info, note) }),
        Ok(Err(e)) => {
            let _ = thread.join();
            Err(e)
        }
        Err(_) => Err("native recorder thread died during startup".into()),
    }
}

impl Recorder for NativeRecorder {
    fn alive(&self) -> bool {
        !self.thread.is_finished()
    }

    fn info(&self) -> String {
        self.info.clone()
    }

    fn pause(&mut self) -> Result<(), String> {
        self.paused.store(true, Ordering::SeqCst);
        Ok(())
    }

    fn resume(&mut self) -> Result<(), String> {
        self.paused.store(false, Ordering::SeqCst);
        Ok(())
    }

    fn stop(self: Box<Self>) -> Result<(), String> {
        self.stop.store(true, Ordering::SeqCst);
        match self.done.recv_timeout(STOP_TIMEOUT) {
            Ok(r) => {
                let _ = self.thread.join();
                r
            }
            Err(_) => Err("native recorder did not stop in time".into()),
        }
    }
}

struct Platform;

impl Platform {
    fn init() -> Result<Platform, String> {
        // S_FALSE / RPC_E_CHANGED_MODE just mean COM is already set up on this thread.
        unsafe { _ = CoInitializeEx(None, COINIT_MULTITHREADED).ok() };
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) }.map_err(|e| format!("Media Foundation startup: {e}"))?;
        unsafe { timeBeginPeriod(1) };
        Ok(Platform)
    }
}

impl Drop for Platform {
    fn drop(&mut self) {
        unsafe {
            timeEndPeriod(1);
            _ = MFShutdown();
        }
    }
}

fn run(s: &Settings, out: &Path, stop: &AtomicBool, paused: &Arc<AtomicBool>, ready: &mpsc::Sender<Result<Option<&'static str>, String>>) -> Result<(), String> {
    let _platform = Platform::init()?;
    let mut cap = Capture::new()?;
    writer::has_hardware_encoder(s.codec, cap.luid)?;
    let with_audio = s.audio != AudioSource::None;
    let start = Instant::now();
    let fmt = Format { codec: s.codec, quality: s.quality, width: cap.width, height: cap.height, fps: s.fps, audio: with_audio };
    let w = Arc::new(Mutex::new(Writer::new(&cap.device, &fmt, out, start)?));

    let audio = if with_audio {
        let (w, paused) = (w.clone(), paused.clone());
        let sink = Box::new(move |samples: &[f32]| {
            // paused sound is dropped; audio time counts samples, so it resumes with no gap
            if paused.load(Ordering::SeqCst) {
                return;
            }
            if let Ok(mut w) = w.lock() {
                w.write_audio(samples);
            }
        });
        Some(AudioPipeline::start(s.audio, s.loopback_pid, s.mic.as_ref().map(|m| m.id.as_str()), sink)?)
    } else {
        None
    };
    let _ = ready.send(Ok(audio.as_ref().and_then(AudioPipeline::note)));

    let result = capture_loop(&mut cap, &w, s.fps, start, stop, paused);
    if let Some(a) = audio {
        a.stop();
    }
    let fin = w.lock().map_err(|_| "writer poisoned".to_string())?.finalize();
    result.and(fin)
}

/// Time spent paused: `update` is called every frame tick with the flag.
#[derive(Default)]
struct PauseClock {
    since: Option<Instant>,
    total: Duration,
}

impl PauseClock {
    /// True while paused; the total grows when a pause ends.
    fn update(&mut self, paused: bool, now: Instant) -> bool {
        match (paused, self.since) {
            (true, None) => self.since = Some(now),
            (false, Some(t)) => {
                self.total += now.saturating_duration_since(t);
                self.since = None;
            }
            _ => {}
        }
        paused
    }
}

fn capture_loop(cap: &mut Capture, w: &Mutex<Writer>, fps: u32, start: Instant, stop: &AtomicBool, paused: &AtomicBool) -> Result<(), String> {
    let t0 = Instant::now();
    let mut clock = PauseClock::default();
    let at = |n: u64| t0 + Duration::from_nanos(n * 1_000_000_000 / fps as u64);
    let mut n = 0u64;
    while !stop.load(Ordering::SeqCst) {
        let deadline = at(n);
        cap.wait_until(deadline)?;
        if stop.load(Ordering::SeqCst) {
            break;
        }
        if !clock.update(paused.load(Ordering::SeqCst), deadline) && cap.have_frame {
            if let Some((tex, slot)) = cap.snapshot()? {
                let mut g = w.lock().map_err(|_| "writer poisoned".to_string())?;
                g.paused = clock.total;
                g.write_video(&tex, &slot, deadline.max(start));
                if let Some(e) = g.error.clone() {
                    return Err(e);
                }
            }
        }
        n += 1;
        // Fell more than a frame behind: drop frames rather than burst.
        while Instant::now() > at(n + 1) {
            n += 1;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_pause_shifts_timestamps() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut c = PauseClock::default();
        assert!(!c.update(false, at(0)));
        assert!(c.update(true, at(1000)));
        assert!(c.update(true, at(2000)));
        assert!(!c.update(false, at(3500)));
        assert_eq!(c.total, Duration::from_millis(2500));
        // a frame right after resume lands right after the last frame before the pause: no gap, no overlap
        assert_eq!(writer::shifted(at(3500), t0, c.total), Duration::from_millis(1000));
        assert_eq!(writer::shifted(at(4000), t0, c.total), Duration::from_millis(1500));
        c.update(true, at(5000));
        c.update(false, at(5100));
        assert_eq!(writer::shifted(at(5100), t0, c.total), Duration::from_millis(2500));
    }

    #[test]
    fn hevc_info_warns_not_crash_safe_h264_does_not() {
        assert!(info_text(Codec::Hevc, 60).ends_with("native HEVC is not crash-safe"));
        assert!(!info_text(Codec::H264, 60).contains("crash-safe"));
    }
}
