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

mod win_tests {
    use recorder::meeting::win::*;
    use recorder::meeting::Sources;

    #[test]
    fn looks_blocked_threshold() {
        assert!(looks_blocked(1.9));
        assert!(!looks_blocked(2.0));
    }

    #[test]
    fn consent_in_use_needs_started_and_zero_stop() {
        assert!(consent_in_use(Some(5), Some(0)));
        assert!(!consent_in_use(Some(5), Some(9)));
        assert!(!consent_in_use(Some(5), None));
        assert!(!consent_in_use(Some(0), Some(0)));
        assert!(!consent_in_use(None, Some(0)));
    }

    #[test]
    fn subkey_filter_skips_the_nonpackaged_container() {
        assert!(!is_app_key("NonPackaged"));
        assert!(!is_app_key(""));
        assert!(is_app_key("MSTeams_8wekyb3d8bbwe"));
        assert!(is_app_key("C:#Program Files#Zoom#bin#Zoom.exe"));
    }

    #[test]
    fn exe_from_wide_stops_at_nul() {
        let mut w: Vec<u16> = "Zoom.exe".encode_utf16().collect();
        w.extend([0, 'x' as u16, 'y' as u16]);
        assert_eq!(exe_from_wide(&w), "Zoom.exe");
        assert_eq!(exe_from_wide(&"a.exe".encode_utf16().collect::<Vec<_>>()), "a.exe");
        assert_eq!(exe_from_wide(&[0, 65]), "");
    }

    #[test]
    fn window_entry_keeps_only_visible_unowned_titled() {
        let w = window_entry(true, false, "Meet - x", 7, 9).unwrap();
        assert_eq!((w.pid, w.title.as_str(), w.hwnd), (7, "Meet - x", 9));
        assert!(window_entry(false, false, "t", 1, 1).is_none());
        assert!(window_entry(true, true, "t", 1, 1).is_none());
        assert!(window_entry(true, false, "", 1, 1).is_none());
    }

    #[test]
    fn mean_luma_of_pixels() {
        let black = [0u8, 0, 0, 255].repeat(4);
        assert_eq!(mean_luma_bgra(&black), Some(0.0));
        let white = [255u8, 255, 255, 255].repeat(4);
        assert!((mean_luma_bgra(&white).unwrap() - 255.0).abs() < 0.01);
        // BGRA red: 0.2126 * 255
        let red = [0u8, 0, 255, 255].repeat(2);
        assert!((mean_luma_bgra(&red).unwrap() - 54.2).abs() < 0.1);
        let green = [0u8, 255, 0, 255];
        assert!((mean_luma_bgra(&green).unwrap() - 182.4).abs() < 0.1);
        let blue = [255u8, 0, 0, 255];
        assert!((mean_luma_bgra(&blue).unwrap() - 18.4).abs() < 0.1);
        assert_eq!(mean_luma_bgra(&[]), None);
    }

    #[test]
    fn real_sources_do_not_panic_and_list_this_process() {
        let s = WinSources;
        assert!(s.processes().iter().any(|p| p.pid == std::process::id()));
        let _ = s.mic_users();
        let _ = s.windows();
        assert!(mean_luma_of_window(0).is_none());
    }

    fn r(l: i32, t: i32, rt: i32, b: i32) -> Rect {
        Rect { left: l, top: t, right: rt, bottom: b }
    }

    #[test]
    fn visible_part_is_the_intersection_or_none() {
        let screen = r(-1920, 0, 1920, 1080);
        assert_eq!(visible_part(r(100, 100, 300, 300), screen), Some(r(100, 100, 300, 300)));
        assert_eq!(visible_part(r(1800, 1000, 2200, 1400), screen), Some(r(1800, 1000, 1920, 1080)));
        assert_eq!(visible_part(r(-2100, -50, -1800, 200), screen), Some(r(-1920, 0, -1800, 200)));
        assert_eq!(visible_part(r(-1500, 10, -1400, 90), screen), Some(r(-1500, 10, -1400, 90)));
        assert_eq!(visible_part(r(3000, 0, 3200, 100), screen), None);
        assert_eq!(visible_part(r(-32000, -32000, -31840, -31970), screen), None);
        assert_eq!(visible_part(r(1920, 0, 2000, 50), screen), None);
        assert_eq!(visible_part(r(0, 1080, 50, 1200), screen), None);
        assert_eq!(visible_part(r(-2000, 5, -1920, 50), screen), None);
        assert_eq!(visible_part(r(5, 5, 5, 50), screen), None);
        assert_eq!(visible_part(r(5, 5, 50, 5), screen), None);
    }

    #[test]
    fn scan_plan_reads_root_without_container_and_nonpackaged_whole() {
        assert_eq!(scan_plan(), [("", true), ("NonPackaged", false)]);
    }
}

#[test]
fn notice_gates_detection_and_reopens_after_an_unanswered_start() {
    use recorder::meeting::{detector_may_run, should_show_notice};
    use recorder::settings::Settings;
    // (detect, seen) -> (notice due, detector may run)
    for (detect, seen, due, run) in [(false, false, false, false), (false, true, false, false), (true, false, true, false), (true, true, false, true)] {
        let s = Settings { meeting_detect: detect, meeting_notice_seen: seen, ..Settings::default() };
        assert_eq!((should_show_notice(detect, seen), detector_may_run(&s)), (due, run), "detect {detect} seen {seen}");
    }
}
