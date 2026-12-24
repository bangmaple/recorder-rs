use super::capture::{Device, Opener, Stream};
use std::collections::VecDeque;
use windows::Win32::Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE};
use wasapi::{
    initialize_mta, AudioClient, DeviceState, Direction, SampleType, StreamMode, WaveFormat,
};

const EVENT_TIMEOUT_MS: u32 = 100;
// Fixed because get_device_period is not implemented for process loopback clients.
const PROCESS_BUFFER_HNS: i64 = 200_000;

pub(crate) struct WasapiOpener;

impl Opener for WasapiOpener {
    fn open(&self, d: Device) -> Result<Box<dyn Stream>, String> {
        open(d, None).map(|s| Box::new(s) as Box<dyn Stream>)
    }

    fn open_mic(&self, id: &str) -> Result<Box<dyn Stream>, String> {
        open(Device::Mic, Some(id)).map(|s| Box::new(s) as Box<dyn Stream>)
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

/// `mic` picks the capture device by id instead of the default one.
fn open(dev: Device, mic: Option<&str>) -> Result<WasapiStream, String> {
    initialize_mta().ok().map_err(|e| format!("COM initialization failed: {e}"))?;
    let format = WaveFormat::new(32, 32, &SampleType::Float, 48_000, 2, None);
    let (client, what) = match dev {
        Device::Process(pid) => {
            // Activation succeeds for a pid that is gone and then delivers only silence, with no fallback.
            if !running(pid) {
                return Err("app audio target is not running".into());
            }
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
            let device = match mic {
                Some(id) => {
                    let d = enumerator.get_device(id).map_err(|e| format!("microphone not found: {e}"))?;
                    // an unplugged device is still found by its id
                    if !matches!(d.get_state(), Ok(DeviceState::Active)) {
                        return Err("microphone is not active".into());
                    }
                    d
                }
                None => enumerator.get_default_device(&direction).map_err(|e| match dev {
                    Device::Mic => "no microphone found".to_string(),
                    _ => format!("no {what} found: {e}"),
                })?,
            };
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

/// False only when the pid is certainly gone: a process we may not open counts as running.
fn running(pid: u32) -> bool {
    // SAFETY: the handle comes from OpenProcess and is closed here.
    unsafe {
        match OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            Ok(h) => {
                let exited = WaitForSingleObject(h, 0) == WAIT_OBJECT_0;
                let _ = CloseHandle(h);
                !exited
            }
            Err(e) => e.code() != ERROR_INVALID_PARAMETER.to_hresult(),
        }
    }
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
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    #[test]
    fn non_finite_samples_become_zero() {
        let mut bytes = Vec::new();
        for s in [0.5f32, f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.25] {
            bytes.extend(s.to_le_bytes());
        }
        bytes.push(0xFF); // trailing partial sample ignored
        assert_eq!(bytes_to_samples(&bytes), [0.5, 0.0, 0.0, 0.0, -0.25]);
    }

    #[test]
    fn a_gone_pid_fails_to_open() {
        // Windows activates loopback for a pid nobody has and delivers silence, so there would be no fallback note.
        let mut child = std::process::Command::new("cmd").args(["/c", "exit"]).spawn().expect("spawn cmd");
        child.wait().expect("wait cmd");
        // `child` still holds the process handle: the pid exists, the process has exited
        for pid in [0u32, u32::MAX - 3, child.id()] {
            let (tx, rx) = mpsc::channel();
            thread::spawn(move || {
                let _ = tx.send(open(Device::Process(pid), None).map(|_| ()));
            });
            let r = rx.recv_timeout(Duration::from_secs(20)).expect("activation hung or panicked");
            assert!(r.is_err(), "pid {pid} opened");
        }
    }
}
