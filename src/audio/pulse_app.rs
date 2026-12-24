//! One app's sound on PipeWire. `parec` makes a capture node that nobody links (`node.autoconnect=false`); `pw-link`
//! adds links from the output ports of the process tree's playback streams to it. The app's own links are not touched,
//! so it stays on its speakers, nothing is loaded into the server, and the links die with the capture node.

use super::capture::Stream;
use super::pulse::{run, ParecStream};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

// ponytail: polled, so a new or restarted stream is in the file up to this late; `pw-dump --monitor` if that shows.
const RELINK: Duration = Duration::from_millis(300);
const TAP_TIMEOUT: Duration = Duration::from_secs(3);
/// Time the session manager would need to link the tap by itself, if the server ignored `node.autoconnect=false`.
const SETTLE: Duration = Duration::from_millis(200);

#[derive(Debug, Default, PartialEq)]
pub(crate) struct Links {
    /// (output port, input port) still to be linked.
    pub add: Vec<(u64, u64)>,
    /// Links into the tap that do not come from the app: a microphone or another program must never be in the file.
    pub remove: Vec<u64>,
}

fn number(v: Option<&Value>) -> Option<u64> {
    let v = v?;
    v.as_u64().or_else(|| v.as_str()?.parse().ok())
}

/// What to change so that the node `tap` hears exactly the process tree of `root`. `None`: `tap` has no ports yet.
pub(crate) fn plan(dump: &Value, root: u32, tap: &str, parent: &dyn Fn(u32) -> Option<u32>) -> Option<Links> {
    let objects = dump.as_array()?;
    let of_type = |t: &'static str| {
        objects.iter().filter(move |o| o.get("type").and_then(Value::as_str).is_some_and(|x| x.ends_with(t)))
    };
    let prop = |o: &'static str, v: &Value| number(v.pointer("/info/props")?.get(o));
    let clients: HashMap<u64, &Value> = of_type(":Client").filter_map(|c| Some((number(c.get("id"))?, c))).collect();
    let in_tree = |mut pid: u32| {
        for _ in 0..64 {
            if pid == root {
                return true;
            }
            match parent(pid) {
                Some(p) if p > 1 => pid = p,
                _ => break,
            }
        }
        false
    };
    let mut tap_id = None;
    let mut wanted = Vec::new();
    for n in of_type(":Node") {
        let Some(id) = number(n.get("id")) else { continue };
        let text = |k: &str| n.pointer("/info/props").and_then(|p| p.get(k)).and_then(Value::as_str);
        if text("node.name") == Some(tap) {
            tap_id = Some(id);
        } else if text("media.class") == Some("Stream/Output/Audio") {
            // `pipewire.sec.pid` is pipewire-pulse's own pid for PulseAudio clients, so it comes last
            let client = prop("client.id", n).and_then(|c| clients.get(&c));
            let pid = prop("application.process.id", n)
                .or_else(|| client.and_then(|c| prop("application.process.id", c)))
                .or_else(|| client.and_then(|c| prop("pipewire.sec.pid", c)));
            if pid.and_then(|p| u32::try_from(p).ok()).is_some_and(in_tree) {
                wanted.push(id);
            }
        }
    }
    let tap_id = tap_id?;
    let (mut left, mut right, mut outputs) = (None, None, Vec::new());
    for p in of_type(":Port") {
        let (Some(id), Some(node)) = (number(p.get("id")), prop("node.id", p)) else { continue };
        let Some(props) = p.pointer("/info/props") else { continue };
        let text = |k: &str| props.get(k).and_then(Value::as_str).unwrap_or("");
        let monitor = props.get("port.monitor").is_some_and(|m| m == &Value::Bool(true) || m == "true");
        match (text("port.direction"), text("audio.channel")) {
            ("in", "FL") if node == tap_id => left = Some(id),
            ("in", "FR") if node == tap_id => right = Some(id),
            ("out", channel) if wanted.contains(&node) && !monitor => outputs.push((id, channel)),
            _ => {}
        }
    }
    let (left, right) = (left?, right?);
    let mut links = Links::default();
    let mut linked = Vec::new();
    for l in of_type(":Link") {
        let end = |k: &str| number(l.get("info").and_then(|i| i.get(k)));
        if end("input-node-id") != Some(tap_id) {
            continue;
        }
        let Some(id) = number(l.get("id")) else { continue };
        if end("output-node-id").is_some_and(|n| wanted.contains(&n)) {
            linked.extend(end("output-port-id").zip(end("input-port-id")));
        } else {
            links.remove.push(id);
        }
    }
    for (port, channel) in outputs {
        let to: &[u64] = match channel {
            "LFE" => &[],
            "FL" | "SL" | "RL" | "AUX0" => &[left],
            "FR" | "SR" | "RR" | "AUX1" => &[right],
            _ => &[left, right],
        };
        links.add.extend(to.iter().map(|&input| (port, input)).filter(|l| !linked.contains(l)));
    }
    links.add.sort_unstable();
    Some(links)
}

/// The parent pid in the text of `/proc/<pid>/stat`; the command name in brackets may hold spaces and brackets.
pub(crate) fn ppid(stat: &str) -> Option<u32> {
    stat.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse().ok()
}

fn proc_parent(pid: u32) -> Option<u32> {
    ppid(&std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
}

/// The graph as it is now, planned for `tap`.
fn look(root: u32, tap: &str) -> Result<Option<Links>, String> {
    let dump = serde_json::from_str(&run("pw-dump", &[])?).map_err(|e| format!("pw-dump output is not JSON: {e}"))?;
    Ok(plan(&dump, root, tap, &proc_parent))
}

/// A link that fails (its stream just ended) is planned again on the next look.
fn apply(links: &Links) {
    for id in &links.remove {
        let _ = run("pw-link", &["-d", &id.to_string()]);
    }
    for (out, input) in &links.add {
        let _ = run("pw-link", &[&out.to_string(), &input.to_string()]);
    }
}

struct AppStream {
    parec: ParecStream,
    relinker: Option<(mpsc::Sender<()>, JoinHandle<()>)>,
}

impl Stream for AppStream {
    fn read(&mut self) -> Result<Vec<f32>, ()> {
        self.parec.read()
    }
}

impl Drop for AppStream {
    fn drop(&mut self) {
        if let Some((stop, thread)) = self.relinker.take() {
            drop(stop);
            let _ = thread.join();
        }
    } // then `parec` is killed, and its node takes the links with it
}

/// Records the sound of `root` and its descendants. `Err` (no PipeWire, no such process) makes the caller fall back to
/// all system sound. A silent app is not an error: its streams are linked when they appear.
pub(crate) fn open(root: u32) -> Result<Box<dyn Stream>, String> {
    static TAPS: AtomicU32 = AtomicU32::new(0);
    // 0 is "pid unknown" and everything descends from 1
    if root <= 1 || proc_parent(root).is_none() {
        return Err(format!("no process {root}"));
    }
    let tap = format!("recorder-app-audio-{}-{}", std::process::id(), TAPS.fetch_add(1, Ordering::Relaxed));
    look(root, &tap)?; // no PipeWire: stop before starting anything
    let parec = ParecStream::spawn_args(
        "parec",
        &["--property=node.autoconnect=false", &format!("--property=node.name={tap}"), "--client-name=recorder-app-audio"],
    )?;
    let mut stream = AppStream { parec, relinker: None };
    let start = Instant::now();
    while look(root, &tap)?.is_none() {
        if start.elapsed() > TAP_TIMEOUT {
            return Err("the capture node for app audio did not appear".to_string());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(SETTLE);
    let links = look(root, &tap)?.ok_or("the capture node for app audio is gone")?;
    if !links.remove.is_empty() {
        return Err("the sound server connected the app-audio capture to another source".to_string());
    }
    apply(&links);
    let (stop, stopped) = mpsc::channel::<()>();
    let thread = std::thread::Builder::new()
        .name("app-audio-links".into())
        .spawn(move || {
            while stopped.recv_timeout(RELINK) == Err(RecvTimeoutError::Timeout) {
                if let Ok(Some(links)) = look(root, &tap) {
                    apply(&links);
                }
            }
        })
        .map_err(|e| format!("cannot spawn app audio thread: {e}"))?;
    stream.relinker = Some((stop, thread));
    Ok(Box::new(stream))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn node(id: u64, class: &str, extra: Value) -> Value {
        let mut props = json!({ "media.class": class });
        props.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        json!({ "id": id, "type": "PipeWire:Interface:Node", "info": { "props": props } })
    }
    fn port(id: u64, node: u64, dir: &str, channel: &str) -> Value {
        json!({ "id": id, "type": "PipeWire:Interface:Port",
                "info": { "direction": dir, "props": { "node.id": node, "port.direction": dir, "audio.channel": channel } } })
    }
    fn link(id: u64, out_node: u64, out: u64, in_node: u64, input: u64) -> Value {
        json!({ "id": id, "type": "PipeWire:Interface:Link",
                "info": { "output-node-id": out_node, "output-port-id": out, "input-node-id": in_node, "input-port-id": input } })
    }
    fn tap() -> Vec<Value> {
        vec![
            node(10, "Stream/Input/Audio", json!({ "node.name": "tap" })),
            port(11, 10, "in", "FL"),
            port(12, 10, "in", "FR"),
            port(13, 10, "out", "FL"), // its monitor port
        ]
    }
    fn stereo(node_id: u64, class: &str, extra: Value) -> Vec<Value> {
        vec![node(node_id, class, extra), port(node_id + 1, node_id, "out", "FL"), port(node_id + 2, node_id, "out", "FR")]
    }
    const PLAY: &str = "Stream/Output/Audio";
    // 100 is the app, 101 its child, 102 its grandchild; 200 is another program
    fn parent(pid: u32) -> Option<u32> {
        match pid {
            101 => Some(100),
            102 => Some(101),
            100 | 200 => Some(1),
            _ => None,
        }
    }
    fn run(parts: Vec<Vec<Value>>) -> Option<Links> {
        plan(&Value::Array(parts.concat()), 100, "tap", &parent)
    }

    #[test]
    fn links_the_streams_of_the_process_and_its_descendants_only() {
        let got = run(vec![
            tap(),
            stereo(20, PLAY, json!({ "application.process.id": 102 })),
            stereo(30, PLAY, json!({ "application.process.id": "100" })),
            stereo(40, PLAY, json!({ "application.process.id": 200 })),
            stereo(50, "Stream/Input/Audio", json!({ "application.process.id": 100 })), // the app's mic stream
            stereo(60, "Audio/Sink", json!({ "application.process.id": 100 })),
        ])
        .expect("tap is there");
        assert_eq!(got.add, vec![(21, 11), (22, 12), (31, 11), (32, 12)]);
        assert!(got.remove.is_empty());
    }

    #[test]
    fn takes_the_pid_from_the_client_when_the_node_has_none() {
        let client = |id: u64, props: Value| json!({ "id": id, "type": "PipeWire:Interface:Client", "info": { "props": props } });
        let got = run(vec![
            tap(),
            vec![client(5, json!({ "application.process.id": 101, "pipewire.sec.pid": 200 })), client(6, json!({ "pipewire.sec.pid": 100 }))],
            stereo(20, PLAY, json!({ "client.id": 5 })),
            stereo(30, PLAY, json!({ "client.id": 6 })),
        ])
        .expect("tap is there");
        assert_eq!(got.add, vec![(21, 11), (22, 12), (31, 11), (32, 12)]);
    }

    #[test]
    fn mono_goes_to_both_sides_lfe_nowhere_and_a_monitor_port_is_not_sound_of_the_app() {
        let mut monitor = port(24, 20, "out", "FL");
        monitor["info"]["props"]["port.monitor"] = json!(true);
        let got = run(vec![
            tap(),
            vec![node(20, PLAY, json!({ "application.process.id": 100 })), port(21, 20, "out", "MONO")],
            vec![port(22, 20, "out", "LFE"), port(23, 20, "out", "RR"), monitor],
        ])
        .expect("tap is there");
        assert_eq!(got.add, vec![(21, 11), (21, 12), (23, 12)]);
    }

    #[test]
    fn keeps_existing_links_and_removes_foreign_ones() {
        let got = run(vec![
            tap(),
            stereo(20, PLAY, json!({ "application.process.id": 100 })),
            stereo(70, "Audio/Source", json!({})),
            vec![link(90, 20, 21, 10, 11), link(91, 70, 71, 10, 12), link(92, 20, 22, 99, 98)],
        ])
        .expect("tap is there");
        assert_eq!(got.add, vec![(22, 12)]);
        assert_eq!(got.remove, vec![91]);
    }

    #[test]
    fn no_tap_no_plan() {
        assert_eq!(run(vec![stereo(20, PLAY, json!({ "application.process.id": 100 }))]), None);
        assert_eq!(run(vec![vec![node(10, "Stream/Input/Audio", json!({ "node.name": "tap" }))]]), None, "no ports yet");
    }

    #[test]
    fn ppid_skips_a_command_name_with_brackets() {
        assert_eq!(ppid("42 (Web Content) (x) S 7 42 42 0"), Some(7));
        assert_eq!(ppid("garbage"), None);
    }

    #[test]
    #[ignore = "needs PipeWire: records the process RR_APP_PID for 8 s into RR_APP_OUT (f32le 48 kHz stereo)"]
    fn record_a_live_app() {
        use std::io::Write;
        let pid = std::env::var("RR_APP_PID").expect("RR_APP_PID").parse().expect("a pid");
        let mut out = std::fs::File::create(std::env::var("RR_APP_OUT").expect("RR_APP_OUT")).expect("create");
        let sink = Box::new(move |s: &[f32]| out.write_all(&s.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<_>>()).expect("write"));
        let p = crate::audio::capture::AudioPipeline::start(crate::settings::AudioSource::System, Some(pid), None, sink).expect("start");
        assert_eq!(p.note(), None, "app-only capture, no fallback");
        std::thread::sleep(Duration::from_secs(8));
        p.stop();
    }
}
