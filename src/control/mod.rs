//! Wire types shared by the GUI's MCP pipe server and the `recorder-mcp` client.

use crate::settings::AudioSource;
use serde::{Deserialize, Serialize};

pub const NOT_RUNNING: &str = "Recorder app is not running; ask the user to open it";
pub const DENIED: &str = "The user denied the request";
pub const TIMED_OUT: &str = "No answer from the user within 60 s";
pub const NOT_AGENTS: &str = "Only recordings started by an agent can be stopped";
pub const RATE: &str = "Too many requests; wait a second";
pub const JOB_BUSY: &str = "Another agent job is running";
pub const BUSY: &str = "Busy: recording, starting/stopping or exporting";
pub const BAD_NAME: &str = "invalid name";

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum AudioArg {
    System,
    Mic,
    Both,
    None,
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
pub struct Cut {
    pub start_s: f64,
    pub end_s: f64,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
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
#[serde(tag = "op", content = "args", rename_all = "snake_case")]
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
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Status {
    pub gui_running: bool,
    pub recording: bool,
    pub elapsed_s: u64,
    pub engine: String,
    pub output_path: Option<String>,
    pub started_by_agent: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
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
}

pub type Reply = Result<Response, String>;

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
}
