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

#[derive(Clone, Copy)]
enum Device {
    Loopback,
    Mic,
}

pub struct AudioPipeline {
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

impl AudioPipeline {
    pub fn start(
        src: AudioSource,
        mut sink: Box<dyn FnMut(&[f32]) + Send>,
    ) -> Result<AudioPipeline, String> {
        let devices: &[Device] = match src {
            AudioSource::None => return Err("no audio source".into()),
            AudioSource::System => &[Device::Loopback],
            AudioSource::Mic => &[Device::Mic],
            AudioSource::Both => &[Device::Loopback, Device::Mic],
        };
        let mixer = Arc::new(Mutex::new(Mixer::new(devices.len())));
        let mut pipeline = AudioPipeline { stop: Arc::new(AtomicBool::new(false)), threads: vec![] };

        for (idx, &dev) in devices.iter().enumerate() {
            let (ready_tx, ready_rx) = mpsc::channel();
            let (stop, mixer) = (pipeline.stop.clone(), mixer.clone());
            let handle = thread::Builder::new()
                .name("audio-capture".into())
                .spawn(move || capture_thread(dev, idx, mixer, stop, ready_tx))
                .map_err(|e| format!("cannot spawn audio capture thread: {e}"))?;
            pipeline.threads.push(handle);
            match ready_rx.recv() {
                Ok(Ok(())) => {}
                Ok(Err(e)) => return Err(e),
                Err(_) => return Err("audio capture thread died during startup".into()),
            }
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
                    sink(&tick);
                    n += 1;
                }
            })
            .map_err(|e| format!("cannot spawn audio mixer thread: {e}"))?;
        pipeline.threads.push(handle);
        Ok(pipeline)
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
    mixer: Arc<Mutex<Mixer>>,
    stop: Arc<AtomicBool>,
    ready: mpsc::Sender<Result<(), String>>,
) {
    match open(dev) {
        Ok((client, event, capture)) => {
            let _ = ready.send(Ok(()));
            let mut queue: VecDeque<u8> = VecDeque::new();
            while !stop.load(Ordering::Relaxed) {
                // Loopback delivers no events while the render device is silent; a timeout is normal.
                let _ = event.wait_for_event(EVENT_TIMEOUT_MS);
                while matches!(capture.get_next_packet_size(), Ok(Some(n)) if n > 0) {
                    if capture.read_from_device_to_deque(&mut queue).is_err() {
                        return;
                    }
                }
                if queue.is_empty() {
                    continue;
                }
                let samples = bytes_to_samples(queue.make_contiguous());
                queue.clear();
                if let Ok(mut m) = mixer.lock() {
                    m.push(idx, &samples);
                }
            }
            let _ = client.stop_stream();
        }
        Err(e) => {
            let _ = ready.send(Err(e));
        }
    }
}

fn open(
    dev: Device,
) -> Result<(AudioClient, wasapi::Handle, wasapi::AudioCaptureClient), String> {
    initialize_mta().ok().map_err(|e| format!("COM initialization failed: {e}"))?;
    let enumerator =
        wasapi::DeviceEnumerator::new().map_err(|e| format!("audio device enumerator failed: {e}"))?;
    let (direction, what) = match dev {
        Device::Loopback => (Direction::Render, "system audio device"),
        Device::Mic => (Direction::Capture, "microphone"),
    };
    let device = enumerator.get_default_device(&direction).map_err(|e| match dev {
        Device::Mic => "no microphone found".to_string(),
        Device::Loopback => format!("no {what} found: {e}"),
    })?;
    let mut client = device
        .get_iaudioclient()
        .map_err(|e| format!("{what} audio client failed: {e}"))?;
    let format = WaveFormat::new(32, 32, &SampleType::Float, 48_000, 2, None);
    let (_, min_period) = client
        .get_device_period()
        .map_err(|e| format!("{what} period query failed: {e}"))?;
    let mode = StreamMode::EventsShared { autoconvert: true, buffer_duration_hns: min_period };
    client
        .initialize_client(&format, &Direction::Capture, &mode)
        .map_err(|e| format!("{what} initialization failed: {e}"))?;
    let event = client
        .set_get_eventhandle()
        .map_err(|e| format!("{what} event handle failed: {e}"))?;
    let capture = client
        .get_audiocaptureclient()
        .map_err(|e| format!("{what} capture client failed: {e}"))?;
    client.start_stream().map_err(|e| format!("{what} start failed: {e}"))?;
    Ok((client, event, capture))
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
}
