//! Audio capture through the PulseAudio protocol (PulseAudio and PipeWire's pulse server both speak it).
//! Device discovery shells out to `pactl`; samples come from a `parec` child writing raw f32le to a pipe.
use super::capture::{Device, Opener, Stream};
use crate::platform::process::spawn;
use serde_json::Value;
use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

const READ_TIMEOUT: Duration = Duration::from_millis(100);
const PACTL_TIMEOUT: Duration = Duration::from_secs(5);

/// `plan` picks sources only; one app's sound is `pulse_app`. Never shown (`AudioPipeline` turns a failed
/// `Device::Process` open into `FALLBACK_NOTE` and captures all system sound).
pub const PER_APP_UNAVAILABLE: &str = "per-app audio capture is not available through the PulseAudio protocol";
pub const PACTL_MISSING: &str = "pactl was not found: install the PulseAudio utilities (pulseaudio-utils or pipewire-pulse)"; // tr
pub const PAREC_MISSING: &str = "parec was not found: install the PulseAudio utilities (pulseaudio-utils or pipewire-pulse)"; // tr

#[derive(Debug, Clone, PartialEq)]
pub struct SourceInfo {
    pub name: String,
    pub is_monitor: bool,
    pub description: String,
}

/// Reads `pactl --format=json list sources`. Only the fields the planner needs; a monitor is a source whose name ends
/// in `.monitor` or whose `device.class` property says so.
pub(crate) fn parse_sources(json: &str) -> Result<Vec<SourceInfo>, String> {
    let v: Value = serde_json::from_str(json).map_err(|e| format!("pactl source list is not JSON: {e}"))?;
    let list = v.as_array().ok_or("pactl source list is not an array")?;
    list.iter()
        .map(|s| {
            let name = s.get("name").and_then(Value::as_str).ok_or("pactl source without a name")?;
            let class = s.pointer("/properties/device.class").and_then(Value::as_str).unwrap_or("");
            Ok(SourceInfo {
                name: name.to_string(),
                is_monitor: name.ends_with(".monitor") || class == "monitor",
                description: s.get("description").and_then(Value::as_str).unwrap_or("").to_string(),
            })
        })
        .collect()
}

/// Picks the source to record. Loopback is the monitor of the default sink: with EasyEffects as the default sink that
/// is the post-EQ signal, which is what the user hears.
pub(crate) fn plan(default_sink: &str, default_source: &str, sources: &[SourceInfo], d: Device) -> Result<String, String> {
    match d {
        Device::Process(_) => Err(PER_APP_UNAVAILABLE.to_string()),
        Device::Mic if default_source.is_empty() => Err("no default microphone".to_string()),
        Device::Mic => Ok(default_source.to_string()),
        Device::Loopback => {
            let monitor = format!("{default_sink}.monitor");
            if default_sink.is_empty() || !sources.iter().any(|s| s.is_monitor && s.name == monitor) {
                return Err(format!("no monitor source {monitor} for the default sound output"));
            }
            Ok(monitor)
        }
    }
}

/// The chosen microphone, only if it is listed now: `parec` would silently record another one.
pub(crate) fn pick_mic(sources: &[SourceInfo], id: &str) -> Result<String, String> {
    sources.iter().find(|s| !s.is_monitor && s.name == id).map(|s| s.name.clone()).ok_or_else(|| format!("no microphone {id}"))
}

/// One `parec` child streaming f32le 48 kHz stereo. A reader thread drains the pipe so `read` can time out.
pub struct ParecStream {
    child: Child,
    rx: Receiver<Vec<u8>>,
    carry: Vec<u8>,
}

impl ParecStream {
    pub fn spawn(program: &str, source: &str) -> Result<ParecStream, String> {
        ParecStream::spawn_args(program, &[&format!("--device={source}")])
    }

    pub(crate) fn spawn_args(program: &str, args: &[&str]) -> Result<ParecStream, String> {
        let mut cmd = Command::new(crate::platform::tools::program(program));
        cmd.args(args)
        .args([
            "--format=float32le",
            "--rate=48000",
            "--channels=2",
            "--latency-msec=10",
            "--raw",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
        let mut child = spawn(cmd).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound { PAREC_MISSING.to_string() } else { format!("cannot start parec: {e}") }
        })?;
        let Some(mut out) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err("parec gave no output pipe".to_string());
        };
        let (tx, rx) = mpsc::channel();
        let reader = std::thread::Builder::new().name("parec-reader".into()).spawn(move || {
            let mut buf = vec![0u8; 16 * 1024];
            while let Ok(n) = out.read(&mut buf) {
                if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
        if let Err(e) = reader {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("cannot spawn parec reader thread: {e}"));
        }
        Ok(ParecStream { child, rx, carry: Vec::new() })
    }

    /// Samples that arrived within 100 ms (empty on timeout); `Err` once parec has ended.
    #[allow(clippy::result_unit_err, reason = "Err(()) only means parec has ended; the caller needs no detail")]
    pub fn read(&mut self) -> Result<Vec<f32>, ()> {
        match self.rx.recv_timeout(READ_TIMEOUT) {
            Ok(chunk) => self.carry.extend_from_slice(&chunk),
            Err(RecvTimeoutError::Timeout) => return Ok(Vec::new()),
            Err(RecvTimeoutError::Disconnected) => return Err(()),
        }
        while let Ok(chunk) = self.rx.try_recv() {
            self.carry.extend_from_slice(&chunk);
        }
        let whole = self.carry.len() / 4 * 4;
        let samples = self.carry[..whole].as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
        self.carry.drain(..whole);
        Ok(samples)
    }
}

impl Drop for ParecStream {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Stream for ParecStream {
    fn read(&mut self) -> Result<Vec<f32>, ()> {
        ParecStream::read(self)
    }
}

pub(crate) fn pactl(args: &[&str]) -> Result<String, String> {
    run("pactl", args)
}

/// Runs a sound server tool with a deadline; stdout as text.
pub(crate) fn run(tool: &str, args: &[&str]) -> Result<String, String> {
    let mut cmd = Command::new(crate::platform::tools::program(tool));
    // a decimal-comma locale would break the JSON numbers
    cmd.env("LC_NUMERIC", "C").args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = spawn(cmd).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound && tool == "pactl" { PACTL_MISSING.to_string() } else { format!("cannot start {tool}: {e}") }
    })?;
    let mut out = child.stdout.take().ok_or_else(|| format!("{tool} gave no output pipe"))?;
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = out.read_to_string(&mut s);
        s
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) if start.elapsed() < PACTL_TIMEOUT => std::thread::sleep(Duration::from_millis(10)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{tool} did not answer: is the sound server running?"));
            }
            Err(e) => return Err(format!("{tool} failed: {e}")),
        }
    };
    let text = reader.join().map_err(|_| format!("{tool} reader panicked"))?;
    if status.success() { Ok(text) } else { Err(format!("{tool} {} failed ({status})", args.join(" "))) }
}

pub(crate) struct PulseOpener;

pub(crate) fn real_opener() -> Box<dyn Opener> {
    Box::new(PulseOpener)
}

impl Opener for PulseOpener {
    fn open(&self, d: Device) -> Result<Box<dyn Stream>, String> {
        if let Device::Process(pid) = d {
            return super::pulse_app::open(pid);
        }
        let sources = parse_sources(&pactl(&["--format=json", "list", "sources"])?)?;
        let sink = pactl(&["get-default-sink"])?;
        let source = pactl(&["get-default-source"])?;
        let name = plan(sink.trim(), source.trim(), &sources, d)?;
        Ok(Box::new(ParecStream::spawn("parec", &name)?))
    }

    fn open_mic(&self, id: &str) -> Result<Box<dyn Stream>, String> {
        let sources = parse_sources(&pactl(&["--format=json", "list", "sources"])?)?;
        Ok(Box::new(ParecStream::spawn("parec", &pick_mic(&sources, id)?)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCES: &str = include_str!("../../tests/fixtures/pactl/sources.json");
    const SINK: &str = include_str!("../../tests/fixtures/pactl/default_sink.txt");

    #[test]
    fn pulse_refuses_an_unknown_or_monitor_source() {
        let s = parse_sources(SOURCES).expect("fixture parses");
        let real = &s.iter().find(|x| !x.is_monitor).expect("a microphone").name;
        assert_eq!(pick_mic(&s, real).as_ref(), Ok(real));
        assert!(pick_mic(&s, "easyeffects_sink.monitor").is_err());
        assert!(pick_mic(&s, "unplugged").is_err());
    }

    #[test]
    fn parse_sources_fixture_has_two_monitors() {
        let s = parse_sources(SOURCES).expect("fixture parses");
        assert_eq!(s.len(), 4);
        assert_eq!(s.iter().filter(|x| x.is_monitor).count(), 2);
        assert!(s.iter().any(|x| x.name == "easyeffects_sink.monitor" && x.description == "Monitor of Easy Effects Sink"));
        assert!(parse_sources("not json").is_err());
        assert!(parse_sources("{}").is_err());
    }

    #[test]
    fn plan_loopback_uses_default_sink_monitor() {
        let s = parse_sources(SOURCES).expect("parse");
        let sink = SINK.trim();
        assert_eq!(plan(sink, "mic", &s, Device::Loopback).as_deref(), Ok("easyeffects_sink.monitor"));
        // a default sink whose monitor is not listed is an error naming it, never a guess
        let e = plan("ghost_sink", "mic", &s, Device::Loopback).expect_err("no monitor");
        assert!(e.contains("ghost_sink.monitor"), "{e}");
    }

    #[test]
    fn plan_mic_uses_default_source() {
        let s = parse_sources(SOURCES).expect("parse");
        assert_eq!(plan("x", "easyeffects_source", &s, Device::Mic).as_deref(), Ok("easyeffects_source"));
        assert!(plan("x", "", &s, Device::Mic).is_err(), "no default source");
    }

    #[test]
    fn plan_process_is_refused_with_fallback_note() {
        let s = parse_sources(SOURCES).expect("parse");
        assert_eq!(plan("x", "y", &s, Device::Process(42)), Err(PER_APP_UNAVAILABLE.to_string()));
    }
}
