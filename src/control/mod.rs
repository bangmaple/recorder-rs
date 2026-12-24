//! Wire types shared by the GUI's MCP pipe server and the `recorder-mcp` client.

use crate::settings::AudioSource;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

pub mod activity;
mod ipc;
#[cfg(windows)]
pub(crate) use ipc::create_feed_pipe;
pub mod jobs;
pub mod names;
pub mod pipe;
pub mod policy;
pub mod settings_patch;
mod token;
#[cfg(unix)]
pub(crate) mod unix_token;
pub mod volume;
pub mod wire;

pub const NOT_RUNNING: &str = "Recorder app is not running; ask the user to open it";
pub const DENIED: &str = "The user denied the request";
pub const TIMED_OUT: &str = "No answer from the user within 60 s";
pub const NOT_AGENTS: &str = "Only recordings started by an agent can be stopped";
pub const RATE: &str = "Too many requests; wait a second";
pub const JOB_BUSY: &str = "Another agent job is running";
pub const BUSY: &str = "Busy: recording, starting/stopping or exporting";
pub const BAD_NAME: &str = "invalid name";
pub const BAD_MAX_SECONDS: &str = "max_seconds must be 1 to 14400";
pub const MAX_SECONDS: u32 = 14_400;

#[cfg_attr(any(feature = "mcp", feature = "remote"), derive(schemars::JsonSchema))]
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum AudioArg {
    System,
    Mic,
    Both,
    None,
}

impl From<AudioSource> for AudioArg {
    fn from(s: AudioSource) -> Self {
        match s {
            AudioSource::None => AudioArg::None,
            AudioSource::System => AudioArg::System,
            AudioSource::Mic => AudioArg::Mic,
            AudioSource::Both => AudioArg::Both,
        }
    }
}

impl From<AudioArg> for AudioSource {
    fn from(a: AudioArg) -> Self {
        match a {
            AudioArg::System => AudioSource::System,
            AudioArg::Mic => AudioSource::Mic,
            AudioArg::Both => AudioSource::Both,
            AudioArg::None => AudioSource::None,
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Cut {
    pub start_s: f64,
    pub end_s: f64,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ExportArgs {
    pub name: String,
    pub cuts: Vec<Cut>,
    pub join: Vec<String>,
    pub fps: Option<u32>,
    pub height: Option<u32>,
    pub subtitles: Option<String>,
    pub out_name: Option<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(tag = "op", content = "args", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Status,
    ListRecordings { limit: Option<u32> },
    GetRecordingInfo { name: String },
    StartRecording { audio: Option<AudioArg>, max_seconds: Option<u32> },
    StopRecording,
    OpenInEditor { name: String },
    ExportVideo(ExportArgs),
    TranscribeToSrt { name: String, language: String },
    JobStatus { id: u64 },
    DeleteRecording { name: String, confirm: bool },
    /// The settings a remote client may read, with the app's microphones.
    GetSettings,
    SetSettings(settings_patch::SettingsPatch),
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Status {
    pub gui_running: bool,
    pub recording: bool,
    pub elapsed_s: u64,
    pub engine: String,
    /// Bare file name of the running recording in the Videos folder (never a path).
    pub output_name: Option<String>,
    pub started_by_agent: bool,
    /// Title (from the local library, untrusted text) of the game being recorded, else None.
    pub game: Option<String>,
    pub recording_game: bool,
    /// Starting, stopping, exporting or running an agent job: no start or settings change now.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub busy: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RecInfo {
    pub name: String,
    pub size_bytes: u64,
    pub modified_unix: i64,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub enum Response {
    Status(Status),
    Recordings(Vec<RecInfo>),
    Info(serde_json::Value),
    Started { name: String },
    Stopped { name: String },
    Job { id: u64 },
    JobState { id: u64, done: bool, progress: f64, result: Option<Result<String, String>> },
    Opened,
    Deleted,
    /// `{"settings": settings_patch::readable, "mics": [{"id", "name"}]}`.
    Settings(serde_json::Value),
}

pub type Reply = Result<Response, String>;

/// Who sent a request that did not come from the app's own UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Caller {
    /// An MCP client (stdio or HTTP).
    Agent,
    /// A paired phone; `device` is its cleaned name, `may_start` what the PC allowed it.
    Remote { device: String, may_start: bool },
}

/// The one way a transport hands a request to the app.
pub trait Gate: Send + Sync + 'static {
    /// Blocking. `gone` turns true when the client left.
    fn call(&self, caller: &Caller, req: Request, gone: &Arc<AtomicBool>) -> Reply;
    /// `call` for an agent that came over the network with the token named `token`.
    fn call_network(&self, _token: &str, req: Request, gone: &Arc<AtomicBool>) -> Reply {
        self.call(&Caller::Agent, req, gone)
    }
    /// An agent on the network read the Videos folder or the settings (those do not go through `call_network`).
    fn read(&self, _token: &str, _req: &Request) {}
    /// The server turned a request away (401/403). `why` is fixed text, never anything the client sent; `unlogged`
    /// counts the refusals left out since the last one reported.
    fn refused(&self, _status: u16, _why: &'static str, _unlogged: u64) {}
    fn videos_dir(&self) -> PathBuf;
    /// The `recorder://settings` resource (`mcp_tools::public_settings`); called on the server's thread, so keep it cheap.
    fn settings_json(&self) -> serde_json::Value;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_wire_format() {
        let r: Request = serde_json::from_str(r#"{"op":"start_recording","args":{"audio":"mic","max_seconds":60}}"#).unwrap();
        assert_eq!(r, Request::StartRecording { audio: Some(AudioArg::Mic), max_seconds: Some(60) });
        assert_eq!(serde_json::from_str::<Request>(r#"{"op":"status"}"#).unwrap(), Request::Status);
        assert!(serde_json::from_str::<Request>(r#"{"op":"rm_rf","args":{}}"#).is_err());
        assert!(serde_json::from_str::<Request>(r#"{"op":"start_recording","args":{"max_seconds":-1}}"#).is_err());
    }

    #[test]
    fn audio_arg_maps_to_its_source() {
        for (a, w) in [(AudioArg::System, AudioSource::System), (AudioArg::Mic, AudioSource::Mic), (AudioArg::Both, AudioSource::Both), (AudioArg::None, AudioSource::None)] {
            assert_eq!(AudioSource::from(a), w);
        }
    }

    #[test]
    fn unknown_or_misspelled_fields_are_rejected() {
        let ok = r#"{"name":"a.mp4","cuts":[{"start_s":1.0,"end_s":2.0}],"join":[],"fps":null,"height":null,"subtitles":null,"out_name":null}"#;
        assert!(serde_json::from_str::<ExportArgs>(ok).is_ok());
        let extra = ok.replace(r#""join":[]"#, r#""join":[],"bogus":1"#);
        assert!(serde_json::from_str::<ExportArgs>(&extra).is_err());
        assert!(serde_json::from_str::<ExportArgs>(&ok.replace("cuts", "cut")).is_err());
        assert!(serde_json::from_str::<Cut>(r#"{"start_s":1.0,"end_s":2.0,"x":1}"#).is_err());
        assert!(serde_json::from_str::<Request>(r#"{"op":"delete_recording","args":{"name":"a.mp4","confirmm":true}}"#).is_err());
        let req = format!(r#"{{"op":"export_video","args":{extra}}}"#);
        assert!(serde_json::from_str::<Request>(&req).is_err());
    }

    #[test]
    fn requests_round_trip() {
        let all = vec![
            Request::Status,
            Request::ListRecordings { limit: Some(5) },
            Request::GetRecordingInfo { name: "a.mp4".into() },
            Request::StartRecording { audio: Some(AudioArg::Both), max_seconds: None },
            Request::StopRecording,
            Request::OpenInEditor { name: "a.mp4".into() },
            Request::ExportVideo(ExportArgs { name: "a.mp4".into(), cuts: vec![Cut { start_s: 1.0, end_s: 2.5 }], join: vec!["b.mp4".into()], fps: Some(30), height: Some(720), subtitles: Some("a.srt".into()), out_name: None }),
            Request::TranscribeToSrt { name: "a.mp4".into(), language: "en".into() },
            Request::JobStatus { id: 7 },
            Request::DeleteRecording { name: "a.mp4".into(), confirm: true },
            Request::GetSettings,
            Request::SetSettings(settings_patch::SettingsPatch { webcam: Some(true), mic: Some("usb".into()), ..Default::default() }),
        ];
        for r in all {
            let j = serde_json::to_string(&r).unwrap();
            assert_eq!(serde_json::from_str::<Request>(&j).unwrap(), r, "{j}");
        }
    }

    #[test]
    fn replies_round_trip_and_pin_result_shape() {
        let st = Status { gui_running: true, recording: true, elapsed_s: 3, engine: "ffmpeg".into(), output_name: Some("x".into()), started_by_agent: false, game: Some("Portal 2".into()), recording_game: true, busy: false };
        let all: Vec<Reply> = vec![
            Ok(Response::Status(st)),
            Ok(Response::Recordings(vec![RecInfo { name: "a.mp4".into(), size_bytes: 9, modified_unix: -1 }])),
            Ok(Response::Info(serde_json::json!({"k": 1}))),
            Ok(Response::Started { name: "a.mp4".into() }),
            Ok(Response::Stopped { name: "a.mp4".into() }),
            Ok(Response::Job { id: 1 }),
            Ok(Response::JobState { id: 1, done: false, progress: 0.5, result: None }),
            Ok(Response::JobState { id: 1, done: true, progress: 1.0, result: Some(Ok("o.mp4".into())) }),
            Ok(Response::JobState { id: 1, done: true, progress: 1.0, result: Some(Err("boom".into())) }),
            Ok(Response::Opened),
            Ok(Response::Deleted),
            Ok(Response::Settings(serde_json::json!({"mics": []}))),
            Err(DENIED.to_string()),
        ];
        for r in all {
            let j = serde_json::to_string(&r).unwrap();
            assert_eq!(serde_json::from_str::<Reply>(&j).unwrap(), r, "{j}");
        }
        let js = |r: Option<Result<String, String>>| serde_json::to_value(Response::JobState { id: 1, done: true, progress: 1.0, result: r }).unwrap();
        assert_eq!(js(Some(Ok("o".into())))["JobState"]["result"], serde_json::json!({"Ok": "o"}));
        assert_eq!(js(Some(Err("e".into())))["JobState"]["result"], serde_json::json!({"Err": "e"}));
        assert_eq!(js(None)["JobState"]["result"], serde_json::Value::Null);
        assert_eq!(serde_json::to_string(&Reply::Err("e".into())).unwrap(), r#"{"Err":"e"}"#);
    }
}
