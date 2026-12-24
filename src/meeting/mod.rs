pub mod linux;
#[cfg(target_os = "macos")]
pub mod macos;
pub mod win;
pub mod tracker;

use serde::{Deserialize, Serialize};
use std::sync::Arc;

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

/// A process recording from the microphone right now, as Linux and macOS name it: the binary (Linux) or the bundle
/// identifier (macOS). Their sound servers say who captures, so no process or window list is needed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Capture {
    pub pid: u32,
    pub name: String,
}

pub trait Sources {
    /// Some: this source answers with the capturing processes and the three Windows lists are not read.
    fn captures(&self) -> Option<Vec<Capture>> {
        None
    }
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

/// `id` is the bundle identifier `base` or one of its helpers (`com.google.Chrome.helper`).
fn bundle(id: &str, base: &str) -> bool {
    id.strip_prefix(base).is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
}

/// Which meeting app a capturing process is. A browser says nothing about the site it is on, so any browser capture
/// is reported as `Meet`. Safari captures through WebKit's GPU process, which other WebKit apps share.
fn app_of(name: &str) -> Option<MeetingApp> {
    const BROWSERS: &[&str] = &["chrome", "chromium", "chromium-browser", "msedge", "firefox", "firefox-bin", "brave", "opera", "vivaldi-bin"];
    const BROWSER_IDS: &[&str] = &["com.google.Chrome", "com.microsoft.edgemac", "org.mozilla.firefox", "com.brave.Browser", "com.apple.Safari", "com.apple.WebKit.GPU"];
    let any = |ids: &[&str]| ids.iter().any(|b| bundle(name, b));
    if matches!(name, "teams" | "teams-for-linux") || name.starts_with("rusty-teams") || any(&["com.microsoft.teams", "com.microsoft.teams2", "org.rusty-teams.teams"]) {
        Some(MeetingApp::Teams)
    } else if name == "zoom" || any(&["us.zoom"]) {
        Some(MeetingApp::Zoom)
    } else {
        (BROWSERS.contains(&name) || any(BROWSER_IDS)).then_some(MeetingApp::Meet)
    }
}

/// Teams, then Zoom, then a browser: the same order as on Windows.
fn from_captures(c: &[Capture]) -> Option<Meeting> {
    [MeetingApp::Teams, MeetingApp::Zoom, MeetingApp::Meet].into_iter().find_map(|app| {
        c.iter().find(|c| app_of(&c.name) == Some(app)).map(|c| Meeting { app, pid: c.pid, hwnd: None })
    })
}

/// Official Teams, and rusty-teams under its own name or its release file name.
fn is_teams_exe(exe: &str) -> bool {
    matches!(exe, "ms-teams.exe" | "teams.exe") || (exe.starts_with("rusty-teams") && exe.ends_with(".exe"))
}

/// The system's microphone users. Empty where meeting recording is not offered (the Slint app on macOS, or a macOS
/// without process objects), so detection can never offer a recording that would fail.
pub fn system_sources() -> Arc<dyn Sources + Send + Sync> {
    use crate::platform::caps::{support, Capability, Support};
    if support(Capability::MeetingCapture) == Support::Yes {
        #[cfg(target_os = "linux")]
        return Arc::new(linux::PulseSources);
        #[cfg(target_os = "macos")]
        return Arc::new(macos::CoreAudioSources);
    }
    Arc::new(win::WinSources)
}

pub fn detect(s: &dyn Sources) -> Option<Meeting> {
    if let Some(c) = s.captures() {
        return from_captures(&c);
    }
    let in_use: Vec<String> = s.mic_users().iter().filter(|u| u.in_use).filter_map(|u| exe_of_key(&u.key)).collect();
    let uses = |names: &[&str]| in_use.iter().any(|e| names.contains(&e.as_str()));
    let procs = s.processes();
    let wins = s.windows();
    let of = |names: &'static [&'static str]| procs.iter().filter(move |p| names.contains(&p.exe.to_lowercase().as_str()));
    let win_of = |pid: u32| wins.iter().find(|w| w.pid == pid).map(|w| w.hwnd);

    if in_use.iter().any(|e| is_teams_exe(e)) {
        let mut all: Vec<&Proc> = procs.iter().filter(|p| is_teams_exe(&p.exe.to_lowercase())).collect();
        // the client that holds the mic first: official Teams and rusty-teams may both be running
        all.sort_by_key(|p| !in_use.contains(&p.exe.to_lowercase()));
        let mic = |p: &&&Proc| in_use.contains(&p.exe.to_lowercase()) && win_of(p.pid).is_some();
        if let Some(p) = all.iter().find(mic).or_else(|| all.iter().find(|p| win_of(p.pid).is_some())).or(all.first()) {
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

#[cfg(all(test, target_os = "macos"))]
mod macos_tests {
    use super::*;

    #[test]
    fn macos_asks_core_audio_where_meeting_capture_is_on() {
        use crate::platform::caps::{support, Capability, Support};
        assert_eq!(system_sources().captures().is_some(), support(Capability::MeetingCapture) == Support::Yes);
    }
}
