pub mod win;
pub mod tracker;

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

pub struct MicUser {
    pub key: String,
    pub in_use: bool,
}

pub struct Proc {
    pub pid: u32,
    pub exe: String,
}

pub struct Win {
    pub pid: u32,
    pub title: String,
    pub hwnd: isize,
}

pub trait Sources {
    fn mic_users(&self) -> Vec<MicUser>;
    fn processes(&self) -> Vec<Proc>;
    fn windows(&self) -> Vec<Win>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Meeting {
    pub app: MeetingApp,
    pub pid: u32,
    pub hwnd: Option<isize>,
}

pub fn exe_of_key(key: &str) -> Option<String> {
    if key.starts_with("MSTeams_") {
        return Some("ms-teams.exe".into());
    }
    let exe = key.rsplit('#').next()?.to_lowercase();
    (exe.len() > 4 && exe.ends_with(".exe")).then_some(exe)
}

pub fn detect(s: &dyn Sources) -> Option<Meeting> {
    let in_use: Vec<String> = s.mic_users().iter().filter(|u| u.in_use).filter_map(|u| exe_of_key(&u.key)).collect();
    let uses = |names: &[&str]| in_use.iter().any(|e| names.contains(&e.as_str()));
    let procs = s.processes();
    let wins = s.windows();
    let of = |names: &'static [&'static str]| procs.iter().filter(move |p| names.contains(&p.exe.to_lowercase().as_str()));
    let win_of = |pid: u32| wins.iter().find(|w| w.pid == pid).map(|w| w.hwnd);

    const TEAMS: &[&str] = &["ms-teams.exe", "teams.exe"];
    if uses(TEAMS) {
        let all: Vec<&Proc> = of(TEAMS).collect();
        if let Some(p) = all.iter().find(|p| win_of(p.pid).is_some()).or(all.first()) {
            return Some(Meeting { app: MeetingApp::Teams, pid: p.pid, hwnd: win_of(p.pid) });
        }
    }
    if uses(&["zoom.exe"]) {
        if let Some(p) = of(&["zoom.exe"]).next() {
            return Some(Meeting { app: MeetingApp::Zoom, pid: p.pid, hwnd: win_of(p.pid) });
        }
    }
    const BROWSERS: &[&str] = &["chrome.exe", "msedge.exe"];
    if uses(BROWSERS) {
        // the window must belong to the browser that holds the mic (Edge in a call, Chrome with a Meet tab: not this one)
        let w = wins.iter().find(|w| {
            w.title.starts_with("Meet - ") && of(BROWSERS).any(|p| p.pid == w.pid && in_use.contains(&p.exe.to_lowercase()))
        })?;
        return Some(Meeting { app: MeetingApp::Meet, pid: w.pid, hwnd: Some(w.hwnd) });
    }
    None
}

/// The first-run notice is due while detection is on but was never acknowledged (also at startup after a quit before OK).
pub fn should_show_notice(detect: bool, seen: bool) -> bool {
    detect && !seen
}

/// The detector may prompt or auto-start only once the user has seen the notice (Task 7 gate).
pub fn detector_may_run(s: &crate::settings::Settings) -> bool {
    s.meeting_detect && s.meeting_notice_seen
}

/// What the GUI is doing when a meeting is seen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Gui {
    pub recording: bool,
    pub busy: bool,
    pub exporting: bool,
    pub agent_job: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Drop the event: detection may not run, or the app is set to Never.
    Ignore,
    /// Keep the event and ask again next poll: the user is recording, starting/stopping, or exporting.
    Wait,
    Prompt,
    AutoStart,
}

/// Order matters: detection gate, then Never, then the busy gate, then Start automatically.
pub fn decide_action(s: &crate::settings::Settings, app: MeetingApp, g: Gui) -> Action {
    if !detector_may_run(s) || s.meeting_never.contains(&app) {
        Action::Ignore
    } else if g.recording || g.busy || g.exporting || g.agent_job {
        Action::Wait
    } else if s.meeting_auto.contains(&app) {
        Action::AutoStart
    } else {
        Action::Prompt
    }
}
