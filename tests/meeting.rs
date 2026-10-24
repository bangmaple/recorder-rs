use recorder::meeting::*;

#[derive(Default)]
struct FakeSources {
    mic: Vec<(&'static str, bool)>,
    procs: Vec<(u32, &'static str)>,
    wins: Vec<(u32, &'static str, isize)>,
}

impl Sources for FakeSources {
    fn mic_users(&self) -> Vec<MicUser> {
        self.mic.iter().map(|(k, u)| MicUser { key: k.to_string(), in_use: *u }).collect()
    }
    fn processes(&self) -> Vec<Proc> {
        self.procs.iter().map(|(p, e)| Proc { pid: *p, exe: e.to_string() }).collect()
    }
    fn windows(&self) -> Vec<Win> {
        self.wins.iter().map(|(p, t, h)| Win { pid: *p, title: t.to_string(), hwnd: *h }).collect()
    }
}

const ZOOM_KEY: &str = "C:#Program Files#Zoom#bin#Zoom.exe";
const CHROME_KEY: &str = "C:#Program Files#Google#Chrome#Application#chrome.exe";
const MEET_TITLE: &str = "Meet - abc-defg-hij - Google Chrome";

#[test]
fn exe_of_key_cases() {
    assert_eq!(exe_of_key("C:#Program Files#Zoom#bin#Zoom.exe").as_deref(), Some("zoom.exe"));
    assert_eq!(exe_of_key("C:#Users#u#AppData#Local#Microsoft#Teams#current#Teams.exe").as_deref(), Some("teams.exe"));
    assert_eq!(exe_of_key("MSTeams_8wekyb3d8bbwe").as_deref(), Some("ms-teams.exe"));
    assert_eq!(exe_of_key("Microsoft.WindowsSoundRecorder_8wekyb3d8bbwe"), None);
    assert_eq!(exe_of_key(""), None);
}

#[test]
fn zoom_mic_in_use_is_a_meeting_with_its_pid() {
    let s = FakeSources { mic: vec![(ZOOM_KEY, true)], procs: vec![(7, "chrome.exe"), (42, "Zoom.exe"), (43, "Zoom.exe")], ..Default::default() };
    let m = detect(&s).unwrap();
    assert_eq!((m.app, m.pid), (MeetingApp::Zoom, 42));
}

#[test]
fn mic_not_in_use_is_nothing() {
    let s = FakeSources { mic: vec![(ZOOM_KEY, false)], procs: vec![(42, "Zoom.exe")], ..Default::default() };
    assert_eq!(detect(&s), None);
}

#[test]
fn browser_needs_meet_title() {
    let mut s = FakeSources {
        mic: vec![(CHROME_KEY, true)],
        procs: vec![(5, "chrome.exe"), (9, "chrome.exe")],
        wins: vec![(5, "YouTube - Google Chrome", 100)],
    };
    assert_eq!(detect(&s), None);
    s.wins.push((9, MEET_TITLE, 200));
    let m = detect(&s).unwrap();
    assert_eq!((m.app, m.pid, m.hwnd), (MeetingApp::Meet, 9, Some(200)));
}

#[test]
fn discord_and_unknown_apps_are_ignored() {
    let s = FakeSources {
        mic: vec![("C:#Users#u#AppData#Local#Discord#app-1#Discord.exe", true), ("Microsoft.WindowsSoundRecorder_8wekyb3d8bbwe", true)],
        procs: vec![(1, "Discord.exe")],
        ..Default::default()
    };
    assert_eq!(detect(&s), None);
}

#[test]
fn first_match_order_is_teams_zoom_meet() {
    let s = FakeSources {
        mic: vec![(CHROME_KEY, true), (ZOOM_KEY, true), ("MSTeams_8wekyb3d8bbwe", true)],
        procs: vec![(1, "chrome.exe"), (2, "Zoom.exe"), (3, "ms-teams.exe")],
        wins: vec![(1, MEET_TITLE, 10)],
    };
    assert_eq!(detect(&s).unwrap().app, MeetingApp::Teams);
    let s = FakeSources { mic: vec![(CHROME_KEY, true), (ZOOM_KEY, true)], ..s };
    assert_eq!(detect(&s).unwrap().app, MeetingApp::Zoom);
}

#[test]
fn exe_compare_is_case_insensitive_and_teams_prefers_windowed_process() {
    let s = FakeSources {
        mic: vec![("MSTeams_8wekyb3d8bbwe", true)],
        procs: vec![(10, "MS-TEAMS.EXE"), (11, "ms-teams.exe")],
        wins: vec![(11, "Chat | Microsoft Teams", 55)],
    };
    let m = detect(&s).unwrap();
    assert_eq!((m.pid, m.hwnd), (11, Some(55)));
}

#[test]
fn meet_title_on_a_non_browser_window_is_ignored() {
    let s = FakeSources { mic: vec![(CHROME_KEY, true)], procs: vec![(1, "chrome.exe"), (2, "notepad.exe")], wins: vec![(2, MEET_TITLE, 9)] };
    assert_eq!(detect(&s), None);
}
