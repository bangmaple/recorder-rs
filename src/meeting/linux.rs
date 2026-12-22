//! Linux: who records from the microphone, asked of PipeWire or PulseAudio through `pactl` (the same tool the audio
//! backend needs). Works the same on X11 and Wayland. One short-lived `pactl` per 2 s poll, only while detection is on;
//! a second one only when a stream does not name its own process.

use super::Capture;
use serde_json::Value;

fn text<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get("properties")?.get(key)?.as_str()
}

/// `outputs`: `pactl -f json list source-outputs`. `clients` (`list clients`) is read only for a stream without
/// process properties (native PipeWire clients such as `pw-record`). Paused streams and monitor captures (level
/// meters, system sound) are not the microphone.
pub fn captures(outputs: &str, clients: impl FnOnce() -> String) -> Vec<Capture> {
    let list = |s: &str| serde_json::from_str::<Vec<Value>>(s).unwrap_or_default();
    let mut read = Some(clients);
    let mut known: Vec<Value> = Vec::new();
    let mut out = Vec::new();
    for s in list(outputs) {
        if s.get("corked").and_then(Value::as_bool) == Some(true) || text(&s, "stream.monitor") == Some("true") || text(&s, "stream.capture.sink") == Some("true") {
            continue;
        }
        let client = if text(&s, "application.process.binary").is_some() {
            None
        } else {
            if let Some(f) = read.take() {
                known = list(&f());
            }
            let id = s.get("client").and_then(Value::as_str).unwrap_or_default();
            known.iter().find(|c| c.get("index").and_then(Value::as_u64).is_some_and(|i| i.to_string() == id))
        };
        let from = client.unwrap_or(&s);
        let Some(name) = text(from, "application.process.binary") else { continue };
        // pipewire.sec.pid is pipewire-pulse's own pid for PulseAudio clients, so it only comes second
        let pid = text(from, "application.process.id").or_else(|| text(from, "pipewire.sec.pid"));
        out.push(Capture { pid: pid.and_then(|p| p.parse().ok()).unwrap_or(0), name: name.to_lowercase() });
    }
    out
}

#[cfg(target_os = "linux")]
pub struct PulseSources;

#[cfg(target_os = "linux")]
impl super::Sources for PulseSources {
    fn mic_users(&self) -> Vec<super::MicUser> {
        Vec::new()
    }
    fn processes(&self) -> Vec<super::Proc> {
        Vec::new()
    }
    fn windows(&self) -> Vec<super::Win> {
        Vec::new()
    }
    /// A sound server that does not answer means nobody is recording.
    fn captures(&self) -> Option<Vec<Capture>> {
        let list = |what| crate::audio::pulse::pactl(&["--format=json", "list", what]).unwrap_or_default();
        Some(captures(&list("source-outputs"), || list("clients")))
    }
}

/// Run by hand next to a real recording stream: `cargo test --lib live_detect -- --ignored --nocapture`.
#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::meeting::{detect, Sources};

    #[test]
    #[ignore]
    fn live_detect() {
        let t = std::time::Instant::now();
        let seen = PulseSources.captures();
        println!("{:?} in {:?}\nmeeting: {:?}", seen, t.elapsed(), detect(&PulseSources));
    }
}
