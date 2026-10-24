use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MeetingApp {
    Teams,
    Zoom,
    Meet,
}

impl MeetingApp {
    pub fn label(self) -> &'static str {
        match self {
            MeetingApp::Teams => "Teams",
            MeetingApp::Zoom => "Zoom",
            MeetingApp::Meet => "Google Meet",
        }
    }
}
