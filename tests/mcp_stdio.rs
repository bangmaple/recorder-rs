#![cfg(feature = "mcp")]
//! The `recorder-mcp` server driven by a real rmcp client over an in-memory duplex pipe, against a fake GUI on a
//! unique named pipe. Nothing here touches the real pipe, token file, settings or Videos folder.

mod common;
#[allow(dead_code)]
#[path = "../src/bin/recorder-mcp.rs"]
mod server;

use common::{gen, scratch, Spec};
use recorder::control::pipe::{self, Config};
use recorder::control::wire;
use recorder::control::{AudioArg, Reply, Request, Response, Status, NOT_RUNNING};
use rmcp::model::{CallToolRequestParams, CallToolResult, ReadResourceRequestParams, ResourceContents};
use rmcp::service::{RoleClient, RunningService};
use rmcp::ServiceExt;
use serde_json::{json, Value};
use server::{RecorderMcp, Timeouts};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const TOKEN2: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
static N: AtomicUsize = AtomicUsize::new(0);

fn pipe_name() -> String {
    format!("{}-stdio-{}-{}", common::control_base(), std::process::id(), N.fetch_add(1, Ordering::SeqCst))
}

/// A fake GUI: serves `reply` on a unique pipe and records every request it was given.
struct Gui {
    name: String,
    token: Arc<Mutex<String>>,
    seen: Arc<Mutex<Vec<Request>>>,
    server: Option<pipe::Server>,
}

impl Gui {
    fn new(token: &str, reply: impl Fn(&Request) -> Reply + Send + Sync + 'static) -> Gui {
        let name = pipe_name();
        let token = Arc::new(Mutex::new(token.to_string()));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s = seen.clone();
        let handler: pipe::Handler = Arc::new(move |r| {
            s.lock().unwrap().push(r.clone());
            reply(&r)
        });
        let server = pipe::serve_with(&name, token.clone(), handler, Config::default(), Arc::new(AtomicBool::new(false))).unwrap();
        Gui { name, token, seen, server: Some(server) }
    }
    fn seen(&self) -> Vec<Request> {
        self.seen.lock().unwrap().clone()
    }
}

impl Drop for Gui {
    fn drop(&mut self) {
        if let Some(s) = self.server.take() {
            let _ = s.stop();
        }
    }
}

fn status_reply(recording: bool) -> Status {
    Status { gui_running: true, recording, elapsed_s: 7, engine: "ffmpeg".into(), output_name: recording.then(|| "rec_x.mp4".to_string()), started_by_agent: recording, game: None, recording_game: false, busy: false }
}

fn happy(r: &Request) -> Reply {
    match r {
        Request::Status => Ok(Response::Status(status_reply(false))),
        Request::StartRecording { .. } => Ok(Response::Started { name: "rec_2026-01-02_10-00-00.mp4".into() }),
        Request::StopRecording => Ok(Response::Stopped { name: "rec_2026-01-02_10-00-00.mp4".into() }),
        _ => Err("unsupported".into()),
    }
}

fn token_file(dir: &Path, token: &str) -> PathBuf {
    let p = dir.join("mcp.token");
    wire::write_token(&p, token).unwrap();
    p
}

fn fast() -> Timeouts {
    Timeouts { consent: Duration::from_secs(10), short: Duration::from_secs(2), status: Duration::from_secs(2) }
}

/// Server on a missing pipe and a token file under `dir`; videos folder is `dir/videos`.
fn offline(dir: &Path) -> RecorderMcp {
    let v = dir.join("videos");
    std::fs::create_dir_all(&v).unwrap();
    RecorderMcp::new(v, pipe_name(), token_file(dir, TOKEN)).with_timeouts(fast())
}

fn online(dir: &Path, gui: &Gui) -> RecorderMcp {
    let v = dir.join("videos");
    std::fs::create_dir_all(&v).unwrap();
    RecorderMcp::new(v, gui.name.clone(), token_file(dir, TOKEN)).with_timeouts(fast())
}

type Client = RunningService<RoleClient, ()>;

async fn connect(s: RecorderMcp) -> (Client, tokio::task::JoinHandle<()>) {
    let (st, ct) = tokio::io::duplex(1 << 16);
    let h = tokio::spawn(async move {
        let r = s.serve(st).await.expect("server start");
        let _ = r.waiting().await;
    });
    (().serve(ct).await.expect("client start"), h)
}

async fn finish(c: Client, h: tokio::task::JoinHandle<()>) {
    let _ = c.cancel().await;
    tokio::time::timeout(Duration::from_secs(10), h).await.expect("server did not exit").unwrap();
}

/// Every test body runs under a hard limit so a hang fails instead of blocking the suite.
async fn limited<F: Future<Output = ()>>(f: F) {
    tokio::time::timeout(Duration::from_secs(60), f).await.expect("test hung");
}

async fn call(c: &Client, tool: &'static str, args: Value) -> CallToolResult {
    let mut p = CallToolRequestParams::new(tool);
    if let Some(o) = args.as_object() {
        p = p.with_arguments(o.clone());
    }
    c.call_tool(p).await.unwrap_or_else(|e| panic!("{tool}: protocol error {e}"))
}

fn text(r: &CallToolResult) -> String {
    r.content.iter().filter_map(|c| c.as_text().map(|t| t.text.clone())).collect::<Vec<_>>().join("\n")
}

fn ok_json(r: &CallToolResult) -> Value {
    assert_ne!(r.is_error, Some(true), "unexpected tool error: {}", text(r));
    serde_json::from_str(&text(r)).unwrap()
}

fn err_text(r: &CallToolResult) -> String {
    assert_eq!(r.is_error, Some(true), "expected a tool error, got: {}", text(r));
    text(r)
}

async fn tool_schemas(c: &Client) -> std::collections::BTreeMap<String, (Value, String)> {
    c.list_all_tools().await.unwrap().into_iter().map(|t| (t.name.to_string(), (Value::Object((*t.input_schema).clone()), t.description.map(|d| d.to_string()).unwrap_or_default()))).collect()
}

/// The integer bounds of a (nullable) property.
fn bounds(schema: &Value, prop: &str) -> (Option<u64>, Option<u64>) {
    let p = &schema["properties"][prop];
    (p["minimum"].as_u64(), p["maximum"].as_u64())
}

#[tokio::test]
async fn tools_and_schemas_match_the_wire_contract() {
    limited(async {
        let d = scratch("stdio-tools");
        let (c, h) = connect(offline(&d)).await;
        let t = tool_schemas(&c).await;
        assert_eq!(t.keys().map(String::as_str).collect::<Vec<_>>(), ["delete_recording", "export_video", "get_recording_info", "get_settings", "job_status", "list_recordings", "open_in_editor", "set_settings", "start_recording", "status", "stop_recording", "transcribe_to_srt"]);
        for (name, (schema, desc)) in &t {
            assert_eq!(schema["type"], "object", "{name}");
            assert!(!desc.is_empty(), "{name}");
        }
        assert_eq!(bounds(&t["list_recordings"].0, "limit"), (Some(1), Some(200)));
        assert_eq!(bounds(&t["start_recording"].0, "max_seconds"), (Some(1), Some(recorder::control::MAX_SECONDS as u64)));
        assert_eq!(t["get_recording_info"].0["required"], json!(["name"]));
        assert_eq!(t["get_recording_info"].0["properties"]["name"]["type"], "string");
        // the closed list of settings, and nothing else gets through
        assert_eq!(t["set_settings"].0["properties"].as_object().unwrap().len(), 15);
        assert!(t["set_settings"].0["properties"].get("output_dir").is_none());
        for n in ["get_recording_info", "list_recordings", "start_recording", "set_settings"] {
            assert_eq!(t[n].0["additionalProperties"], json!(false), "{n} must refuse unknown arguments like control::Request");
        }
        for n in ["status", "stop_recording", "get_settings"] {
            assert_eq!(t[n].0["properties"], json!({}), "{n}");
        }
        // the audio enum is exactly what control::AudioArg accepts on the wire
        let want: Vec<Value> = [AudioArg::System, AudioArg::Mic, AudioArg::Both, AudioArg::None].iter().map(|a| serde_json::to_value(a).unwrap()).collect();
        assert_eq!(t["start_recording"].0["$defs"]["Audio"]["enum"], Value::Array(want));
        // what an agent reads: consent, stop rule, bare names
        assert!(t["start_recording"].1.contains("Allow") && t["start_recording"].1.contains("60 seconds"), "{}", t["start_recording"].1);
        assert!(t["stop_recording"].1.contains("only stops a recording that an agent started"), "{}", t["stop_recording"].1);
        assert!(t["get_recording_info"].1.contains("bare file name") && t["get_recording_info"].1.contains("Videos folder"));
        assert!(t["list_recordings"].1.contains("untrusted"));
        assert!(t["status"].1.contains("untrusted"), "{}", t["status"].1);
        for n in ["start_recording", "stop_recording", "export_video", "transcribe_to_srt", "open_in_editor", "delete_recording"] {
            assert!(t[n].1.ends_with("If refused, do not retry; tell the user."), "{n}: {}", t[n].1);
        }
        finish(c, h).await;
    })
    .await;
}

#[tokio::test]
async fn status_without_gui_says_not_running() {
    limited(async {
        let d = scratch("stdio-status-off");
        let (c, h) = connect(offline(&d)).await;
        let r = call(&c, "status", json!({})).await;
        let v = ok_json(&r);
        assert_eq!(v["gui_running"], false);
        assert_eq!((v["recording"].clone(), v["output_name"].clone()), (json!(false), Value::Null));
        assert_eq!(r.structured_content.as_ref().unwrap()["gui_running"], false);
        finish(c, h).await;
    })
    .await;
}

#[tokio::test]
async fn status_with_gui_reports_its_state() {
    limited(async {
        let d = scratch("stdio-status-on");
        let gui = Gui::new(TOKEN, |_| Ok(Response::Status(status_reply(true))));
        let (c, h) = connect(online(&d, &gui)).await;
        let v = ok_json(&call(&c, "status", json!({})).await);
        assert_eq!((v["gui_running"].clone(), v["recording"].clone(), v["output_name"].clone()), (json!(true), json!(true), json!("rec_x.mp4")));
        assert_eq!(gui.seen(), vec![Request::Status]);
        finish(c, h).await;
    })
    .await;
}

#[tokio::test]
async fn status_refused_by_the_gui_is_a_tool_error_not_not_running() {
    limited(async {
        let d = scratch("stdio-status-refused");
        let gui = Gui::new(TOKEN, |_| Err("Busy".into()));
        let (c, h) = connect(online(&d, &gui)).await;
        assert_eq!(err_text(&call(&c, "status", json!({})).await), "Busy");
        finish(c, h).await;
    })
    .await;
}

#[test]
fn only_a_missing_app_counts_as_gone() {
    assert!(server::app_is_gone(NOT_RUNNING));
    assert!(server::app_is_gone("pipe not owned by this user"));
    assert!(server::app_is_gone("socket not owned by this user"), "the unix wording counts too");
    for other in ["timed out waiting for the recorder", "timed out", "recorder closed the connection", "bad reply", "cancelled", ""] {
        assert!(!server::app_is_gone(other), "{other:?}");
    }
}

#[tokio::test]
async fn status_has_three_outcomes_gone_busy_and_error() {
    limited(async {
        let d = scratch("stdio-status-classes");
        // gone: no pipe, and no token file
        let (c, h) = connect(offline(&d)).await;
        assert_eq!(ok_json(&call(&c, "status", json!({})).await)["gui_running"], false);
        finish(c, h).await;
        let s = RecorderMcp::new(d.join("videos"), pipe_name(), d.join("missing.token")).with_timeouts(fast());
        let (c, h) = connect(s).await;
        assert_eq!(ok_json(&call(&c, "status", json!({})).await)["gui_running"], false);
        finish(c, h).await;
        // busy: the app holds the line past the status timeout
        let gui = Gui::new(TOKEN, |r| {
            std::thread::sleep(Duration::from_millis(600));
            happy(r)
        });
        let t = Timeouts { consent: Duration::from_secs(8), short: Duration::from_secs(8), status: Duration::from_millis(200) };
        let (c, h) = connect(online(&d, &gui).with_timeouts(t)).await;
        assert_eq!(err_text(&call(&c, "status", json!({})).await), server::APP_BUSY);
        finish(c, h).await;
        // any other failure is a tool error carrying its own text, never "not running" and never busy
        let gui2 = Gui::new(TOKEN2, happy);
        let (c, h) = connect(online(&d, &gui2)).await;
        let e = err_text(&call(&c, "status", json!({})).await);
        assert_eq!(e, "bad token");
        finish(c, h).await;
    })
    .await;
}

#[tokio::test]
async fn dropping_an_in_flight_start_closes_the_pipe_so_a_late_allow_starts_nothing() {
    limited(async {
        let d = scratch("stdio-drop");
        let name = pipe_name();
        let raw = common::rawpipe::RawGui::start(&name);
        let s = RecorderMcp::new(d.join("videos"), name, token_file(&d, TOKEN)).with_timeouts(Timeouts { consent: Duration::from_secs(30), short: Duration::from_secs(5), status: Duration::from_secs(1) });
        let (c, h) = connect(s).await;
        let c = Arc::new(c);
        let c2 = c.clone();
        let task = tokio::spawn(async move { call(&c2, "start_recording", json!({})).await });
        let raw = tokio::task::spawn_blocking(move || {
            assert!(raw.wait_request(Duration::from_secs(10)), "start never reached the app");
            raw
        })
        .await
        .unwrap();
        task.abort();
        let _ = task.await;
        let raw = tokio::task::spawn_blocking(move || {
            assert!(raw.client_gone(Duration::from_secs(5)).is_some(), "the pipe stayed open after the agent abandoned the call");
            raw
        })
        .await
        .unwrap();
        tokio::task::spawn_blocking(move || raw.finish()).await.unwrap();
        finish(Arc::try_unwrap(c).ok().expect("client still shared"), h).await;
    })
    .await;
}

#[tokio::test]
async fn list_and_info_work_without_the_gui() {
    limited(async {
        let d = scratch("stdio-list");
        let v = d.join("videos");
        std::fs::create_dir_all(&v).unwrap();
        gen(&v, "old.mp4", Spec::new(160, 120, 10, 1));
        std::thread::sleep(Duration::from_millis(1100));
        gen(&v, "new.mp4", Spec::new(320, 240, 10, 1));
        std::fs::write(v.join("notes.txt"), b"x").unwrap();
        std::fs::write(v.join("busy.part.mp4"), b"x").unwrap();
        let (c, h) = connect(offline(&d)).await;
        let names = |j: &Value| j["recordings"].as_array().unwrap().iter().map(|r| r["name"].as_str().unwrap().to_string()).collect::<Vec<_>>();
        let all = ok_json(&call(&c, "list_recordings", json!({})).await);
        assert_eq!(names(&all), ["new.mp4", "old.mp4"], "newest first, only recordings");
        assert!(all["recordings"][0]["size_bytes"].as_u64().unwrap() > 0 && all["recordings"][0]["modified_unix"].as_i64().unwrap() > 0);
        assert_eq!(names(&ok_json(&call(&c, "list_recordings", json!({"limit": 1})).await)), ["new.mp4"]);
        for bad in [0, 201] {
            assert_eq!(err_text(&call(&c, "list_recordings", json!({"limit": bad})).await), "limit must be 1 to 200");
        }
        let info = ok_json(&call(&c, "get_recording_info", json!({"name": "new.mp4"})).await);
        assert_eq!((info["width"].as_u64(), info["height"].as_u64()), (Some(320), Some(240)));
        finish(c, h).await;
    })
    .await;
}

#[tokio::test]
async fn path_traversal_names_are_tool_errors() {
    limited(async {
        let d = scratch("stdio-names");
        let v = d.join("videos");
        std::fs::create_dir_all(&v).unwrap();
        gen(&d, "outside.mp4", Spec::new(64, 64, 10, 1));
        gen(&v, "a.mp4", Spec::new(64, 64, 10, 1));
        let (c, h) = connect(offline(&d)).await;
        let outside = d.join("outside.mp4").to_string_lossy().to_string();
        for bad in [r"..\outside.mp4", "../outside.mp4", outside.as_str(), r"sub\a.mp4", "a.mp4:zone", "nul.mp4", "a.mp4 ", "a.part.mp4", "", "missing.mp4", "\u{202e}a.mp4", "a\n.mp4"] {
            let e = err_text(&call(&c, "get_recording_info", json!({"name": bad})).await);
            assert!(e.starts_with("invalid name"), "{bad:?}: {e}");
            assert!(!e.contains("outside"), "{bad:?}: {e}");
        }
        assert_eq!(ok_json(&call(&c, "get_recording_info", json!({"name": "a.mp4"})).await)["width"], 64);
        finish(c, h).await;
    })
    .await;
}

#[tokio::test]
async fn mutating_tools_without_gui_return_the_fixed_not_running_error() {
    limited(async {
        let d = scratch("stdio-notrunning");
        let (c, h) = connect(offline(&d)).await;
        for (tool, args) in [
            ("start_recording", json!({})),
            ("start_recording", json!({"audio": "mic", "max_seconds": 5})),
            ("stop_recording", json!({})),
            ("export_video", json!({"name": "a.mp4"})),
            ("transcribe_to_srt", json!({"name": "a.mp4"})),
            ("open_in_editor", json!({"name": "a.mp4"})),
            ("delete_recording", json!({"name": "a.mp4", "confirm": true})),
            ("job_status", json!({"id": 1})),
        ] {
            assert_eq!(err_text(&call(&c, tool, args).await), NOT_RUNNING, "{tool}");
        }
        finish(c, h).await;
        // no token file at all is the same answer
        let d2 = scratch("stdio-notoken");
        let s = RecorderMcp::new(d2.join("videos"), pipe_name(), d2.join("missing.token")).with_timeouts(fast());
        let (c, h) = connect(s).await;
        assert_eq!(err_text(&call(&c, "start_recording", json!({})).await), NOT_RUNNING);
        finish(c, h).await;
    })
    .await;
}

#[tokio::test]
async fn start_validates_max_seconds_before_asking_the_gui() {
    limited(async {
        let d = scratch("stdio-maxsec");
        let gui = Gui::new(TOKEN, happy);
        let (c, h) = connect(online(&d, &gui)).await;
        for bad in [0, 14401] {
            assert_eq!(err_text(&call(&c, "start_recording", json!({"max_seconds": bad})).await), recorder::control::BAD_MAX_SECONDS);
        }
        assert!(gui.seen().is_empty());
        finish(c, h).await;
    })
    .await;
}

#[tokio::test]
async fn start_and_stop_reach_the_gui_with_the_requested_arguments() {
    limited(async {
        let d = scratch("stdio-startstop");
        let gui = Gui::new(TOKEN, happy);
        let (c, h) = connect(online(&d, &gui)).await;
        let v = ok_json(&call(&c, "start_recording", json!({"audio": "mic", "max_seconds": 60})).await);
        assert_eq!(v, json!({"started": true, "name": "rec_2026-01-02_10-00-00.mp4"}));
        let v = ok_json(&call(&c, "start_recording", json!({})).await);
        assert_eq!(v["name"], "rec_2026-01-02_10-00-00.mp4");
        let v = ok_json(&call(&c, "stop_recording", json!({})).await);
        assert_eq!(v, json!({"stopped": true, "name": "rec_2026-01-02_10-00-00.mp4"}));
        assert_eq!(
            gui.seen(),
            vec![
                Request::StartRecording { audio: Some(AudioArg::Mic), max_seconds: Some(60) },
                Request::StartRecording { audio: None, max_seconds: None },
                Request::StopRecording
            ]
        );
        finish(c, h).await;
    })
    .await;
}

#[tokio::test]
async fn every_audio_choice_maps_to_the_same_wire_value() {
    limited(async {
        let d = scratch("stdio-audio");
        let gui = Gui::new(TOKEN, happy);
        let (c, h) = connect(online(&d, &gui)).await;
        for (arg, want) in [("system", AudioArg::System), ("mic", AudioArg::Mic), ("both", AudioArg::Both), ("none", AudioArg::None)] {
            ok_json(&call(&c, "start_recording", json!({"audio": arg})).await);
            assert_eq!(gui.seen().last(), Some(&Request::StartRecording { audio: Some(want), max_seconds: None }), "{arg}");
        }
        finish(c, h).await;
    })
    .await;
}

#[tokio::test]
async fn app_refusals_come_back_as_tool_errors_with_the_apps_text() {
    limited(async {
        let d = scratch("stdio-refusal");
        let gui = Gui::new(TOKEN, |r| match r {
            Request::StartRecording { .. } => Err(recorder::control::DENIED.into()),
            _ => Err(recorder::control::NOT_AGENTS.into()),
        });
        let (c, h) = connect(online(&d, &gui)).await;
        assert_eq!(err_text(&call(&c, "start_recording", json!({})).await), recorder::control::DENIED);
        assert_eq!(err_text(&call(&c, "stop_recording", json!({})).await), recorder::control::NOT_AGENTS);
        finish(c, h).await;
    })
    .await;
}

#[test]
fn bad_token_is_retried_exactly_once_with_a_fresh_read() {
    let reads = AtomicUsize::new(0);
    let calls = Mutex::new(Vec::new());
    let r = server::retry_once(
        || Ok(["old", "new"][reads.fetch_add(1, Ordering::SeqCst).min(1)].to_string()),
        |t| {
            calls.lock().unwrap().push(t.to_string());
            if t == "old" {
                Ok(Err("bad token".into()))
            } else {
                Ok(Ok(Response::Stopped { name: "x.mp4".into() }))
            }
        },
    );
    assert_eq!(r, Ok(Ok(Response::Stopped { name: "x.mp4".into() })));
    assert_eq!(*calls.lock().unwrap(), ["old", "new"]);
    assert_eq!(reads.load(Ordering::SeqCst), 2);
}

#[test]
fn bad_token_twice_gives_up_after_one_retry() {
    let calls = AtomicUsize::new(0);
    let r = server::retry_once(
        || Ok("t".into()),
        |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(Err("bad token".into()))
        },
    );
    assert_eq!(r, Ok(Err("bad token".into())));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn other_failures_and_success_are_not_retried() {
    for first in [Ok(Err("Busy".to_string())), Err("timed out waiting for the recorder".to_string()), Ok(Ok(Response::Opened))] {
        let calls = AtomicUsize::new(0);
        let r = server::retry_once(
            || Ok("t".into()),
            |_| {
                calls.fetch_add(1, Ordering::SeqCst);
                first.clone()
            },
        );
        assert_eq!(r, first);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
    assert_eq!(server::retry_once(|| Err("gone".into()), |_| panic!("no token, no call")), Err("gone".into()));
}

#[tokio::test]
async fn a_token_regenerated_between_calls_is_picked_up_from_the_file() {
    limited(async {
        let d = scratch("stdio-regen");
        let gui = Gui::new(TOKEN, happy);
        let (c, h) = connect(online(&d, &gui)).await;
        let file = d.join("mcp.token");
        ok_json(&call(&c, "start_recording", json!({})).await);
        *gui.token.lock().unwrap() = TOKEN2.to_string();
        wire::write_token(&file, TOKEN2).unwrap();
        ok_json(&call(&c, "start_recording", json!({})).await);
        // a file that disagrees with the app is a tool error, never a hang
        wire::write_token(&file, TOKEN).unwrap();
        assert_eq!(err_text(&call(&c, "start_recording", json!({})).await), "bad token");
        assert_eq!(gui.seen().len(), 2);
        finish(c, h).await;
    })
    .await;
}

#[test]
fn timeouts_are_70_s_for_consent_ops_and_shorter_for_the_rest() {
    let s = RecorderMcp::new(PathBuf::new(), String::new(), PathBuf::new());
    let t = |r: Request| s.timeout_for(&r).as_secs();
    assert_eq!(t(Request::StartRecording { audio: None, max_seconds: None }), 70);
    assert_eq!(t(Request::StopRecording), 70);
    assert_eq!(t(Request::Status), 1);
    assert_eq!(t(Request::ListRecordings { limit: None }), 5);
    assert_eq!(t(Request::OpenInEditor { name: "a.mp4".into() }), 70);
    assert_eq!(t(Request::DeleteRecording { name: "a.mp4".into(), confirm: true }), 70);
    assert_eq!(t(Request::JobStatus { id: 1 }), 5);
    assert_eq!(t(Request::TranscribeToSrt { name: "a.mp4".into(), language: "en".into() }), 5);
    assert_eq!(t(Request::ExportVideo(export_args("a.mp4"))), 5);
}

fn export_args(name: &str) -> recorder::control::ExportArgs {
    recorder::control::ExportArgs { name: name.into(), cuts: vec![], join: vec![], fps: None, height: None, subtitles: None, out_name: None }
}

/// Any request the app can answer only after the user clicked must be waited for longer than the app's own 60 s.
#[test]
fn every_request_that_can_wait_for_consent_outwaits_the_60_s_consent_timeout() {
    use recorder::control::policy::{decide, Decision, GuiState, Origin};
    let s = RecorderMcp::new(PathBuf::new(), String::new(), PathBuf::new());
    let reqs = vec![
        Request::Status,
        Request::ListRecordings { limit: None },
        Request::GetRecordingInfo { name: "x.mp4".into() },
        Request::StartRecording { audio: None, max_seconds: None },
        Request::StopRecording,
        Request::OpenInEditor { name: "x.mp4".into() },
        Request::ExportVideo(export_args("x.mp4")),
        Request::TranscribeToSrt { name: "x.mp4".into(), language: "en".into() },
        Request::JobStatus { id: 1 },
        Request::DeleteRecording { name: "x.mp4".into(), confirm: true },
    ];
    let mut asking = std::collections::BTreeSet::new();
    for bits in 0..64u32 {
        for origin in [None, Some(Origin::User), Some(Origin::Agent)] {
            for (name, clips) in [(None, vec![]), (Some("x.mp4".to_string()), vec!["x.mp4".to_string()]), (Some("y.mp4".to_string()), vec!["y.mp4".to_string()])] {
                let st = GuiState {
                    recording: bits & 1 != 0,
                    busy: bits & 2 != 0,
                    exporting: bits & 4 != 0,
                    agent_job: bits & 8 != 0,
                    can_stop_user: bits & 16 != 0,
                    editor_dirty: bits & 32 != 0,
                    current_origin: origin,
                    active_name: None,
                    editor_name: name,
                    editor_clips: clips,
                };
                for r in &reqs {
                    if decide(r, &st) == Decision::AskConsent {
                        asking.insert(serde_json::to_value(r).unwrap()["op"].as_str().unwrap().to_string());
                        assert!(s.timeout_for(r) > Duration::from_secs(60), "{r:?} can wait for the user but is given {:?}", s.timeout_for(r));
                    }
                }
            }
        }
    }
    assert_eq!(asking.into_iter().collect::<Vec<_>>(), ["delete_recording", "open_in_editor", "start_recording"], "the policy changed: re-check the timeouts");
}

#[tokio::test]
async fn consent_calls_outwait_the_status_probe() {
    limited(async {
        let d = scratch("stdio-timeouts");
        let gui = Gui::new(TOKEN, |r| {
            std::thread::sleep(Duration::from_millis(700));
            happy(r)
        });
        let t = Timeouts { consent: Duration::from_secs(8), short: Duration::from_secs(8), status: Duration::from_millis(200) };
        let (c, h) = connect(online(&d, &gui).with_timeouts(t)).await;
        // start waits for the slow answer, status gives up quickly and falls back
        assert_eq!(ok_json(&call(&c, "start_recording", json!({})).await)["started"], true);
        assert_eq!(err_text(&call(&c, "status", json!({})).await), server::APP_BUSY, "a slow app is busy, not gone");
        finish(c, h).await;
        // and a consent wait that is too short is a tool error, not a hang
        let t = Timeouts { consent: Duration::from_millis(200), short: Duration::from_secs(8), status: Duration::from_secs(8) };
        let (c, h) = connect(online(&d, &gui).with_timeouts(t)).await;
        let e = err_text(&call(&c, "start_recording", json!({})).await);
        assert!(e.contains("timed out"), "{e}");
        finish(c, h).await;
    })
    .await;
}

#[tokio::test]
async fn a_second_call_waits_behind_an_in_flight_consent() {
    limited(async {
        let d = scratch("stdio-behind");
        let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
        let go_rx = Mutex::new(go_rx);
        let (in_tx, in_rx) = std::sync::mpsc::channel::<()>();
        let in_tx = Mutex::new(in_tx);
        let gui = Gui::new(TOKEN, move |r| {
            if let Request::StartRecording { .. } = r {
                in_tx.lock().unwrap().send(()).unwrap();
                let _ = go_rx.lock().unwrap().recv_timeout(Duration::from_secs(20));
            }
            happy(r)
        });
        let t = Timeouts { consent: Duration::from_secs(15), short: Duration::from_secs(1), status: Duration::from_millis(300) };
        let (c, h) = connect(online(&d, &gui).with_timeouts(t)).await;
        let c = Arc::new(c);
        let c2 = c.clone();
        let first = tokio::spawn(async move { call(&c2, "start_recording", json!({})).await });
        tokio::task::spawn_blocking(move || in_rx.recv_timeout(Duration::from_secs(10)).expect("start never reached the app")).await.unwrap();
        let st = err_text(&call(&c, "status", json!({})).await);
        assert_eq!(st, server::APP_BUSY, "the status probe times out behind the open dialog: busy, not gone");
        go_tx.send(()).unwrap();
        assert_eq!(ok_json(&first.await.unwrap())["started"], true);
        assert_eq!(ok_json(&call(&c, "status", json!({})).await)["gui_running"], true);
        finish(Arc::try_unwrap(c).ok().expect("client still shared"), h).await;
    })
    .await;
}

async fn resource(c: &Client, uri: &str) -> Result<(String, String), String> {
    let r = c.read_resource(ReadResourceRequestParams::new(uri)).await.map_err(|e| e.to_string())?;
    match &r.contents[0] {
        ResourceContents::TextResourceContents { text, mime_type, .. } => Ok((text.clone(), mime_type.clone().unwrap_or_default())),
        _ => panic!("blob"),
    }
}

#[tokio::test]
async fn resources_are_readable_and_hide_the_folder_path() {
    limited(async {
        let d = scratch("stdio-res");
        let v = d.join("videos");
        std::fs::create_dir_all(&v).unwrap();
        gen(&v, "r.mp4", Spec::new(64, 64, 10, 1));
        let settings = d.join("settings.json");
        std::fs::write(&settings, serde_json::to_string(&json!({"output_dir": v, "fps": 24, "mcp_enabled": true, "mcp_can_stop_user_recordings": true})).unwrap()).unwrap();
        let s = RecorderMcp::new(PathBuf::new(), pipe_name(), token_file(&d, TOKEN)).with_settings(settings);
        let (c, h) = connect(s).await;
        let mut uris = c.list_all_resources().await.unwrap().into_iter().map(|r| r.uri).collect::<Vec<_>>();
        uris.sort();
        assert_eq!(uris, ["recorder://recordings", "recorder://settings"]);
        let (rec, mime) = resource(&c, "recorder://recordings").await.unwrap();
        assert_eq!(mime, "application/json");
        let list = ok_json(&call(&c, "list_recordings", json!({})).await);
        assert_eq!(serde_json::from_str::<Value>(&rec).unwrap(), list, "same JSON as the tool");
        assert_eq!(list["recordings"][0]["name"], "r.mp4");
        let (set, mime) = resource(&c, "recorder://settings").await.unwrap();
        assert_eq!(mime, "application/json");
        let sv: Value = serde_json::from_str(&set).unwrap();
        assert_eq!((sv["fps"].clone(), sv["mcp_enabled"].clone(), sv["mcp_can_stop_user_recordings"].clone()), (json!(24), json!(true), json!(true)));
        assert!(sv.get("output_dir").is_none() && !set.contains("videos") && !set.contains(TOKEN), "{set}");
        let mut keys: Vec<&str> = sv.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort();
        assert_eq!(keys, ["after_record", "audio", "codec", "engine", "fps", "mcp_can_stop_user_recordings", "mcp_enabled", "quality"], "exact allow-listed key set");
        assert!(resource(&c, "recorder://nope").await.is_err());
        finish(c, h).await;
    })
    .await;
}

#[tokio::test]
async fn the_videos_folder_follows_the_settings_file_and_a_bad_file_is_left_alone() {
    limited(async {
        let d = scratch("stdio-follow");
        let (a, b) = (d.join("a"), d.join("b"));
        for (dir, n) in [(&a, "from_a.mp4"), (&b, "from_b.mp4")] {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join(n), b"x").unwrap();
        }
        let settings = d.join("settings.json");
        let set = |dir: &Path| std::fs::write(&settings, serde_json::to_string(&json!({"output_dir": dir})).unwrap()).unwrap();
        set(&a);
        let s = RecorderMcp::new(PathBuf::new(), pipe_name(), token_file(&d, TOKEN)).with_settings(settings.clone());
        let (c, h) = connect(s).await;
        let first = |j: Value| j["recordings"][0]["name"].as_str().unwrap().to_string();
        assert_eq!(first(ok_json(&call(&c, "list_recordings", json!({})).await)), "from_a.mp4");
        set(&b);
        assert_eq!(first(ok_json(&call(&c, "list_recordings", json!({})).await)), "from_b.mp4");
        std::fs::write(&settings, "{not json").unwrap();
        assert!(resource(&c, "recorder://settings").await.is_ok());
        assert_eq!(std::fs::read_to_string(&settings).unwrap(), "{not json", "the app's settings file must not be moved or rewritten");
        assert!(!d.join("settings.json.bad").exists());
        finish(c, h).await;
    })
    .await;
}

#[tokio::test]
async fn the_token_never_appears_in_any_result() {
    limited(async {
        let d = scratch("stdio-leak");
        let mut seen = String::new();
        // app refuses the token, app answers, app is away: every path an error or result can take
        let bad = Gui::new(TOKEN2, happy);
        let good = Gui::new(TOKEN, happy);
        for s in [online(&d, &bad), online(&d, &good), offline(&d)] {
            let (c, h) = connect(s).await;
            for (tool, args) in [
                ("status", json!({})),
                ("start_recording", json!({"audio": "both"})),
                ("stop_recording", json!({})),
                ("list_recordings", json!({})),
                ("get_recording_info", json!({"name": "x.mp4"})),
            ] {
                seen += &serde_json::to_string(&call(&c, tool, args).await).unwrap();
            }
            for u in ["recorder://recordings", "recorder://settings"] {
                seen += &resource(&c, u).await.map(|r| r.0).unwrap_or_else(|e| e);
            }
            seen += &serde_json::to_string(&c.list_all_tools().await.unwrap()).unwrap();
            seen += &serde_json::to_string(&c.peer_info()).unwrap();
            finish(c, h).await;
        }
        assert!(seen.len() > 500);
        for t in [TOKEN, TOKEN2, &TOKEN[..16]] {
            assert!(!seen.contains(t), "token leaked");
        }
    })
    .await;
}


fn jobs_gui() -> Gui {
    Gui::new(TOKEN, |r| match r {
        Request::ExportVideo(_) => Ok(Response::Job { id: 3 }),
        Request::TranscribeToSrt { .. } => Ok(Response::Job { id: 4 }),
        Request::OpenInEditor { .. } => Ok(Response::Opened),
        Request::DeleteRecording { .. } => Ok(Response::Deleted),
        Request::JobStatus { id: 3 } => Ok(Response::JobState { id: 3, done: false, progress: 0.4, result: None }),
        Request::JobStatus { id: 4 } => Ok(Response::JobState { id: 4, done: true, progress: 1.0, result: Some(Ok("a_edited.mp4".into())) }),
        Request::JobStatus { id: 5 } => Ok(Response::JobState { id: 5, done: true, progress: 0.2, result: Some(Err("The export failed".into())) }),
        _ => Err(recorder::control::jobs::NO_JOB.into()),
    })
}

#[tokio::test]
async fn the_job_tools_reach_the_app_with_the_wire_values_and_return_ids_and_names_only() {
    limited(async {
        let d = scratch("stdio-jobs");
        let gui = jobs_gui();
        let (c, h) = connect(online(&d, &gui)).await;
        let v = ok_json(&call(&c, "export_video", json!({"name": "a.mp4", "cuts": [{"start_s": 1.0, "end_s": 2.5}], "join": ["b.mp4"], "fps": 30, "height": 720, "out_name": "x"})).await);
        assert_eq!(v, json!({"started": true, "job_id": 3}));
        let v = ok_json(&call(&c, "export_video", json!({"name": "a.mp4", "subtitles": "a.srt"})).await);
        assert_eq!(v["job_id"], 3);
        assert_eq!(ok_json(&call(&c, "transcribe_to_srt", json!({"name": "a.mp4"})).await), json!({"started": true, "job_id": 4}));
        assert_eq!(ok_json(&call(&c, "transcribe_to_srt", json!({"name": "a.mp4", "language": "pt-BR"})).await)["job_id"], 4);
        assert_eq!(ok_json(&call(&c, "open_in_editor", json!({"name": "a.mp4"})).await), json!({"opened": true}));
        assert_eq!(ok_json(&call(&c, "delete_recording", json!({"name": "a.mp4", "confirm": true})).await), json!({"deleted": true}));
        assert_eq!(
            ok_json(&call(&c, "job_status", json!({"id": 3})).await),
            json!({"id": 3, "done": false, "progress": 0.4, "output_name": null, "error": null})
        );
        assert_eq!(
            ok_json(&call(&c, "job_status", json!({"id": 4})).await),
            json!({"id": 4, "done": true, "progress": 1.0, "output_name": "a_edited.mp4", "error": null})
        );
        let v = ok_json(&call(&c, "job_status", json!({"id": 5})).await);
        assert_eq!((v["error"].as_str(), v["output_name"].is_null()), (Some("The export failed"), true));
        assert_eq!(err_text(&call(&c, "job_status", json!({"id": 99})).await), recorder::control::jobs::NO_JOB);
        use recorder::control::{Cut, ExportArgs};
        assert_eq!(
            gui.seen(),
            vec![
                Request::ExportVideo(ExportArgs {
                    name: "a.mp4".into(),
                    cuts: vec![Cut { start_s: 1.0, end_s: 2.5 }],
                    join: vec!["b.mp4".into()],
                    fps: Some(30),
                    height: Some(720),
                    subtitles: None,
                    out_name: Some("x".into())
                }),
                Request::ExportVideo(ExportArgs { subtitles: Some("a.srt".into()), ..export_args("a.mp4") }),
                Request::TranscribeToSrt { name: "a.mp4".into(), language: "auto".into() },
                Request::TranscribeToSrt { name: "a.mp4".into(), language: "pt-BR".into() },
                Request::OpenInEditor { name: "a.mp4".into() },
                Request::DeleteRecording { name: "a.mp4".into(), confirm: true },
                Request::JobStatus { id: 3 },
                Request::JobStatus { id: 4 },
                Request::JobStatus { id: 5 },
                Request::JobStatus { id: 99 },
            ]
        );
        finish(c, h).await;
    })
    .await;
}

#[tokio::test]
async fn bad_job_arguments_are_refused_locally_with_the_apps_own_constants() {
    limited(async {
        let d = scratch("stdio-jobs-local");
        // a live app that would answer anything: it must never be asked
        let gui = jobs_gui();
        let (c, h) = connect(online(&d, &gui)).await;
        use recorder::control::jobs::*;
        let cuts = |n: usize| json!((0..n).map(|i| json!({"start_s": i as f64 * 2.0, "end_s": i as f64 * 2.0 + 1.0})).collect::<Vec<_>>());
        let table: Vec<(&'static str, Value, String)> = vec![
            ("export_video", json!({"name": "a.mp4", "fps": 25}), BAD_FPS.into()),
            ("export_video", json!({"name": "a.mp4", "height": 1000}), BAD_HEIGHT.into()),
            ("export_video", json!({"name": "a.mp4", "cuts": [{"start_s": 2.0, "end_s": 1.0}]}), BAD_CUTS.into()),
            ("export_video", json!({"name": "a.mp4", "cuts": [{"start_s": -1.0, "end_s": 1.0}]}), BAD_CUTS.into()),
            ("export_video", json!({"name": "a.mp4", "cuts": [{"start_s": 0.0, "end_s": 1.0}, {"start_s": 0.5, "end_s": 3.0}]}), BAD_CUTS.into()),
            ("export_video", json!({"name": "a.mp4", "cuts": cuts(MAX_CUTS + 1)}), BAD_CUTS.into()),
            ("export_video", json!({"name": "../a.mp4"}), recorder::control::BAD_NAME.into()),
            ("export_video", json!({"name": "a.mp4", "join": ["..\\b.mp4"]}), recorder::control::BAD_NAME.into()),
            ("export_video", json!({"name": "a.mp4", "out_name": "x/y"}), recorder::control::BAD_NAME.into()),
            ("export_video", json!({"name": "a.mp4", "subtitles": "a.mp4"}), recorder::control::BAD_NAME.into()),
            ("export_video", json!({"name": "a.mp4", "subtitles": "a.srt", "cuts": [{"start_s": 0.0, "end_s": 1.0}]}), BAD_SUBTITLES.into()),
            ("export_video", json!({"name": "a.mp4", "join": vec!["b.mp4"; MAX_JOIN + 1]}), BAD_JOIN.into()),
            ("transcribe_to_srt", json!({"name": "a.mp4", "language": "en:x"}), BAD_LANGUAGE.into()),
            ("transcribe_to_srt", json!({"name": "CON.mp4"}), recorder::control::BAD_NAME.into()),
            ("delete_recording", json!({"name": "a.mp4", "confirm": false}), recorder::control::policy::NEEDS_CONFIRM.into()),
            ("delete_recording", json!({"name": "a.srt", "confirm": true}), recorder::control::BAD_NAME.into()),
        ];
        for (tool, args, want) in table {
            assert_eq!(err_text(&call(&c, tool, args.clone()).await), want, "{tool} {args}");
        }
        // unknown fields and wrong types never reach the app either (a protocol-level refusal)
        for (tool, args) in [
            ("export_video", json!({"name": "a.mp4", "codec": "h264"})),
            ("export_video", json!({"name": "a.mp4", "cuts": [{"start_s": 0.0, "end_s": 1.0, "x": 1}]})),
            ("export_video", json!({"name": "a.mp4", "fps": "30"})),
            ("export_video", json!({})),
            ("delete_recording", json!({"name": "a.mp4"})),
            ("delete_recording", json!({"name": "a.mp4", "confirm": true, "force": true})),
            ("open_in_editor", json!({"name": "a.mp4", "path": "C:\\x"})),
            ("job_status", json!({"id": -1})),
            ("job_status", json!({"id": 1, "all": true})),
            ("transcribe_to_srt", json!({"name": "a.mp4", "model": "base"})),
        ] {
            let mut p = CallToolRequestParams::new(tool);
            p = p.with_arguments(args.as_object().unwrap().clone());
            let r = c.call_tool(p).await;
            assert!(r.is_err() || r.as_ref().unwrap().is_error == Some(true), "{tool} {args} was accepted: {r:?}");
        }
        assert!(gui.seen().is_empty(), "the app was asked: {:?}", gui.seen());
        finish(c, h).await;
    })
    .await;
}

#[tokio::test]
async fn new_tool_schemas_match_the_wire_types() {
    limited(async {
        let d = scratch("stdio-jobs-schema");
        let (c, h) = connect(offline(&d)).await;
        let t = tool_schemas(&c).await;
        for n in ["export_video", "transcribe_to_srt", "open_in_editor", "delete_recording", "job_status"] {
            assert_eq!(t[n].0["additionalProperties"], json!(false), "{n} must refuse unknown arguments");
        }
        let e = &t["export_video"].0;
        // the same field names as control::ExportArgs
        let wire: Value = serde_json::to_value(export_args("a.mp4")).unwrap();
        let mut want: Vec<&str> = wire.as_object().unwrap().keys().map(String::as_str).collect();
        want.sort();
        let mut got: Vec<&str> = e["properties"].as_object().unwrap().keys().map(String::as_str).collect();
        got.sort();
        assert_eq!(got, want);
        assert_eq!(e["required"], json!(["name"]));
        let enum_of = |p: &str| -> Vec<u64> { e["properties"][p]["enum"].as_array().unwrap().iter().filter_map(Value::as_u64).collect() };
        assert_eq!(enum_of("fps"), recorder::control::jobs::FPS.map(u64::from));
        assert_eq!(enum_of("height"), recorder::control::jobs::HEIGHTS.map(u64::from));
        assert_eq!(e["properties"]["cuts"]["maxItems"], json!(recorder::control::jobs::MAX_CUTS));
        assert_eq!(e["properties"]["join"]["maxItems"], json!(recorder::control::jobs::MAX_JOIN));
        let cut = &e["$defs"]["CutArgs"];
        assert_eq!(cut["additionalProperties"], json!(false));
        let cut_wire = serde_json::to_value(recorder::control::Cut { start_s: 0.0, end_s: 1.0 }).unwrap();
        let mut cw: Vec<&str> = cut_wire.as_object().unwrap().keys().map(String::as_str).collect();
        cw.sort();
        let mut cg: Vec<&str> = cut["properties"].as_object().unwrap().keys().map(String::as_str).collect();
        cg.sort();
        assert_eq!(cg, cw);
        assert_eq!(cut["properties"]["start_s"]["minimum"], json!(0.0));
        assert_eq!(t["delete_recording"].0["required"], json!(["name", "confirm"]));
        assert_eq!(t["delete_recording"].0["properties"]["confirm"]["type"], "boolean");
        assert_eq!(t["job_status"].0["required"], json!(["id"]));
        assert_eq!(t["transcribe_to_srt"].0["required"], json!(["name"]));
        let pat = t["transcribe_to_srt"].0["properties"]["language"]["pattern"].as_str().unwrap().to_string();
        assert!(pat.contains("auto"), "{pat}");
        // descriptions: never a file name, never transcript text; what the agent must know
        let all: String = t.values().map(|v| v.1.clone()).collect();
        assert!(t["transcribe_to_srt"].1.contains("transcript text itself is never returned"));
        assert!(t["transcribe_to_srt"].1.contains("nothing is downloaded"));
        assert!(t["export_video"].1.contains("never overwritten") && t["export_video"].1.contains("original is never changed"));
        assert!(t["delete_recording"].1.contains("Allow") && t["delete_recording"].1.contains("60 seconds"));
        assert!(t["job_status"].1.contains("poll"));
        assert!(!all.contains("rec_") && !all.contains(".wav"), "{all}");
        finish(c, h).await;
    })
    .await;
}

#[tokio::test]
async fn dropping_any_new_tool_call_closes_the_pipe() {
    limited(async {
        let d = scratch("stdio-drop-all");
        for (tool, args) in [
            ("export_video", json!({"name": "a.mp4"})),
            ("transcribe_to_srt", json!({"name": "a.mp4"})),
            ("open_in_editor", json!({"name": "a.mp4"})),
            ("delete_recording", json!({"name": "a.mp4", "confirm": true})),
            ("job_status", json!({"id": 1})),
        ] {
            let name = pipe_name();
            let raw = common::rawpipe::RawGui::start(&name);
            let t = Timeouts { consent: Duration::from_secs(30), short: Duration::from_secs(30), status: Duration::from_secs(1) };
            let s = RecorderMcp::new(d.join("videos"), name, token_file(&d, TOKEN)).with_timeouts(t);
            let (c, h) = connect(s).await;
            let c = Arc::new(c);
            let c2 = c.clone();
            let task = tokio::spawn(async move { call(&c2, tool, args).await });
            let raw = tokio::task::spawn_blocking(move || {
                assert!(raw.wait_request(Duration::from_secs(10)), "{tool} never reached the app");
                raw
            })
            .await
            .unwrap();
            task.abort();
            let _ = task.await;
            let raw = tokio::task::spawn_blocking(move || {
                assert!(raw.client_gone(Duration::from_secs(5)).is_some(), "{tool}: the pipe stayed open after the agent abandoned the call");
                raw
            })
            .await
            .unwrap();
            tokio::task::spawn_blocking(move || raw.finish()).await.unwrap();
            finish(Arc::try_unwrap(c).ok().expect("client still shared"), h).await;
        }
    })
    .await;
}

#[tokio::test]
async fn job_status_polls_are_quick_calls() {
    limited(async {
        let d = scratch("stdio-jobs-fast");
        let gui = jobs_gui();
        let (c, h) = connect(online(&d, &gui)).await;
        let t = std::time::Instant::now();
        for _ in 0..10 {
            ok_json(&call(&c, "job_status", json!({"id": 3})).await);
        }
        assert!(t.elapsed() < Duration::from_secs(5), "ten polls took {:?}", t.elapsed());
        finish(c, h).await;
    })
    .await;
}

mod real_bin {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};

    fn spawn(d: &Path, pipe: &str) -> std::process::Child {
        let v = d.join("videos");
        std::fs::create_dir_all(&v).unwrap();
        let settings = d.join("settings.json");
        std::fs::write(&settings, serde_json::to_string(&json!({"output_dir": v})).unwrap()).unwrap();
        Command::new(env!("CARGO_BIN_EXE_recorder-mcp"))
            .env("RECORDER_MCP_PIPE", pipe)
            .env("RECORDER_MCP_TOKEN_FILE", token_file(d, TOKEN))
            .env("RECORDER_MCP_SETTINGS", settings)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    }

    /// Reads a pipe on a thread so a silent process fails the test by timeout instead of hanging it.
    fn lines(r: impl std::io::Read + Send + 'static) -> std::sync::mpsc::Receiver<String> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for l in BufReader::new(r).lines() {
                if tx.send(l.unwrap_or_default()).is_err() {
                    break;
                }
            }
        });
        rx
    }

    fn reap(mut c: std::process::Child) {
        let end = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            if c.try_wait().unwrap().is_some() {
                return;
            }
            if std::time::Instant::now() > end {
                let _ = c.kill();
                let _ = c.wait();
                panic!("recorder-mcp did not exit");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The three debug overrides announce themselves on stderr; without them the test would run against the real files.
    fn expect_overrides(err: &std::sync::mpsc::Receiver<String>) {
        let mut seen = Vec::new();
        while seen.len() < 3 {
            seen.push(err.recv_timeout(Duration::from_secs(20)).expect("recorder-mcp did not announce its test overrides"));
        }
        for v in ["RECORDER_MCP_PIPE", "RECORDER_MCP_TOKEN_FILE", "RECORDER_MCP_SETTINGS"] {
            assert!(seen.iter().any(|l| l.contains(&format!("debug override {v} active"))), "{v} not active: {seen:?}");
        }
    }

    #[test]
    fn closed_stdin_exits_with_nothing_on_stdout_and_no_token_on_stderr() {
        if !cfg!(debug_assertions) {
            return; // the path overrides exist in debug builds only
        }
        let d = scratch("stdio-bin-closed");
        let mut c = spawn(&d, &pipe_name());
        let (out, err) = (lines(c.stdout.take().unwrap()), lines(c.stderr.take().unwrap()));
        expect_overrides(&err);
        drop(c.stdin.take());
        reap(c);
        assert!(out.recv_timeout(Duration::from_millis(500)).is_err(), "stdout must carry only protocol bytes");
        let e: Vec<String> = err.try_iter().collect();
        assert!(!e.join("\n").contains(TOKEN), "{e:?}");
    }

    #[test]
    fn stdout_is_only_json_rpc_lines() {
        if !cfg!(debug_assertions) {
            return;
        }
        let d = scratch("stdio-bin-rpc");
        let mut c = spawn(&d, &pipe_name());
        let (out, err) = (lines(c.stdout.take().unwrap()), lines(c.stderr.take().unwrap()));
        expect_overrides(&err);
        let mut stdin = c.stdin.take().unwrap();
        let mut send = |v: Value| writeln!(stdin, "{v}").unwrap();
        send(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}));
        send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
        send(json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"status","arguments":{}}}));
        send(json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"start_recording","arguments":{"max_seconds":0}}}));
        let mut got = Vec::new();
        while got.len() < 3 {
            let l = out.recv_timeout(Duration::from_secs(20)).expect("no reply");
            let v: Value = serde_json::from_str(&l).unwrap_or_else(|_| panic!("stdout line is not JSON: {l:?}"));
            assert_eq!(v["jsonrpc"], "2.0", "{l}");
            got.push(v);
        }
        let by = |id: i64| got.iter().find(|v| v["id"] == id).unwrap_or_else(|| panic!("no reply {id}")).clone();
        assert!(by(1)["result"]["capabilities"]["tools"].is_object());
        assert!(by(2)["result"]["content"][0]["text"].as_str().unwrap().contains("\"gui_running\":false"));
        assert_eq!(by(3)["result"]["isError"], true);
        assert!(by(3)["result"]["content"][0]["text"].as_str().unwrap().contains(recorder::control::BAD_MAX_SECONDS));
        drop(stdin);
        reap(c);
        for l in out.try_iter() {
            serde_json::from_str::<Value>(&l).unwrap_or_else(|_| panic!("stdout line is not JSON: {l:?}"));
        }
        let e: Vec<String> = err.try_iter().collect();
        assert!(!e.join("\n").contains(TOKEN), "{e:?}");
    }

    #[test]
    fn stdin_eof_with_a_start_in_flight_exits_fast_and_closes_the_pipe() {
        if !cfg!(debug_assertions) {
            return;
        }
        let d = scratch("stdio-bin-eof");
        let name = pipe_name();
        let raw = common::rawpipe::RawGui::start(&name);
        let mut c = spawn(&d, &name);
        let (out, err) = (lines(c.stdout.take().unwrap()), lines(c.stderr.take().unwrap()));
        expect_overrides(&err);
        let mut stdin = c.stdin.take().unwrap();
        let mut send = |v: Value| writeln!(stdin, "{v}").unwrap();
        send(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}));
        send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
        out.recv_timeout(Duration::from_secs(20)).expect("no initialize reply");
        send(json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"start_recording","arguments":{}}}));
        assert!(raw.wait_request(Duration::from_secs(20)), "start never reached the fake app");
        let t0 = std::time::Instant::now();
        drop(stdin);
        reap_within(c, Duration::from_secs(2));
        let gone = raw.client_gone(Duration::from_secs(2)).expect("the pipe stayed open after the agent left");
        assert!(gone.duration_since(t0) < Duration::from_secs(2));
        raw.finish();
    }

    fn reap_within(mut c: std::process::Child, limit: Duration) {
        let end = std::time::Instant::now() + limit;
        loop {
            if c.try_wait().unwrap().is_some() {
                return;
            }
            if std::time::Instant::now() > end {
                let _ = c.kill();
                let _ = c.wait();
                panic!("recorder-mcp did not exit within {limit:?} of stdin closing");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn status_with_a_refused_token_is_an_error_not_not_running() {
    use std::os::unix::fs::PermissionsExt;
    limited(async {
        let d = scratch("stdio-status-refused-token");
        let gui = Gui::new(TOKEN, |_| Ok(Response::Status(status_reply(true))));
        let s = online(&d, &gui);
        // any same-user process can do this; the agent must see an error, not "app not running"
        std::fs::set_permissions(d.join("mcp.token"), std::fs::Permissions::from_mode(0o644)).unwrap();
        let (c, h) = connect(s).await;
        let e = err_text(&call(&c, "status", json!({})).await);
        assert!(e.starts_with("token file refused: "), "{e}");
        assert!(!server::app_is_gone(&e));
        assert!(gui.seen().is_empty());
        finish(c, h).await;
    })
    .await;
}
