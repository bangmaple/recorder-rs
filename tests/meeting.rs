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
    #[cfg(windows)]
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

    // Off Windows `WinSources` reads nothing (pinned by `stub_sources_see_no_meeting_on_non_windows` in the library).
    #[cfg(windows)]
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

    #[test]
    fn region_to_measure_is_none_only_when_nothing_is_left() {
        let strip = r(760, 8, 1160, 48);
        assert_eq!(region_to_measure(r(0, 0, 1920, 1040), None), Some(r(0, 0, 1920, 1040)));
        assert_eq!(region_to_measure(r(0, 0, 1920, 1040), Some(strip)), Some(r(0, 48, 1920, 1040)));
        assert_eq!(region_to_measure(r(800, 10, 1000, 40), Some(strip)), None, "fully covered");
        assert_eq!(region_to_measure(r(5, 5, 5, 50), None), None, "empty stays empty");
    }

    #[test]
    fn region_excluding_keeps_the_largest_part_the_strip_does_not_cover() {
        let strip = r(760, 8, 1160, 48); // 400x40, top-centre of a 1920 screen
        let max = r(0, 0, 1920, 1040);
        assert_eq!(region_excluding(max, strip), r(0, 48, 1920, 1040), "maximised window: measure below the strip");
        assert_eq!(region_excluding(r(100, 100, 900, 700), strip), r(100, 100, 900, 700), "no overlap: untouched");
        assert_eq!(region_excluding(r(0, 60, 1920, 1040), strip), r(0, 60, 1920, 1040), "touching edges is no overlap");
        assert_eq!(region_excluding(r(1000, 0, 1920, 100), strip), r(1160, 0, 1920, 100), "strip over the left: right part");
        assert_eq!(region_excluding(r(0, 0, 900, 100), strip), r(0, 0, 760, 100), "strip over the right: left part");
        assert_eq!(region_excluding(r(0, 0, 1900, 40), strip), r(0, 0, 760, 40), "wide short bar: larger side wins");
        assert!(region_excluding(r(800, 10, 1000, 40), strip).is_empty(), "fully covered: nothing to measure");
        assert!(!region_excluding(max, strip).is_empty());
        let (o, e) = (region_excluding(max, strip), strip);
        assert!(visible_part(o, e).is_none(), "the result must not overlap the strip");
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

#[test]
fn meet_window_must_belong_to_the_browser_holding_the_mic() {
    const EDGE_KEY: &str = "C:#Program Files (x86)#Microsoft#Edge#Application#msedge.exe";
    let mut s = FakeSources {
        mic: vec![(EDGE_KEY, true)],
        procs: vec![(5, "chrome.exe"), (9, "msedge.exe")],
        wins: vec![(5, MEET_TITLE, 100)],
    };
    assert_eq!(detect(&s), None, "Edge holds the mic, the Meet tab is in Chrome");
    s.wins.push((9, "Meet - abc - Microsoft Edge", 200));
    let m = detect(&s).unwrap();
    assert_eq!((m.pid, m.hwnd), (9, Some(200)));
}

mod decide {
    use recorder::meeting::{decide_action, Action, Gui, MeetingApp};
    use recorder::settings::Settings;
    use Action::*;

    const BUSY: [Gui; 4] = [
        Gui { recording: true, busy: false, exporting: false, agent_job: false },
        Gui { recording: false, busy: true, exporting: false, agent_job: false },
        Gui { recording: false, busy: false, exporting: true, agent_job: false },
        Gui { recording: false, busy: false, exporting: false, agent_job: true },
    ];
    const IDLE: Gui = Gui { recording: false, busy: false, exporting: false, agent_job: false };

    fn on(auto: &[MeetingApp], never: &[MeetingApp]) -> Settings {
        Settings { meeting_detect: true, meeting_notice_seen: true, meeting_auto: auto.into(), meeting_never: never.into(), ..Settings::default() }
    }

    #[test]
    fn table() {
        use MeetingApp::*;
        // (settings, app, gui, expected)
        let off = Settings { meeting_detect: false, ..on(&[Zoom], &[]) };
        let unseen = Settings { meeting_notice_seen: false, ..on(&[Zoom], &[]) };
        let rows: Vec<(Settings, MeetingApp, Gui, Action)> = vec![
            (on(&[], &[]), Zoom, IDLE, Prompt),
            (on(&[Zoom], &[]), Zoom, IDLE, AutoStart),
            (on(&[Zoom], &[]), Teams, IDLE, Prompt),
            (on(&[], &[Zoom]), Zoom, IDLE, Ignore),
            (on(&[], &[Zoom]), Meet, IDLE, Prompt),
            (on(&[Zoom], &[Zoom]), Zoom, IDLE, Ignore), // hand-edited file: Never wins
            (off.clone(), Zoom, IDLE, Ignore),
            (unseen.clone(), Zoom, IDLE, Ignore),
        ];
        for (s, app, g, want) in rows {
            assert_eq!(decide_action(&s, app, g), want, "{app:?} {g:?} auto={:?} never={:?} detect={} seen={}", s.meeting_auto, s.meeting_never, s.meeting_detect, s.meeting_notice_seen);
        }
        for g in BUSY {
            assert_eq!(decide_action(&on(&[], &[]), Zoom, g), Wait, "ask: {g:?}");
            assert_eq!(decide_action(&on(&[Zoom], &[]), Zoom, g), Wait, "auto: {g:?}");
            assert_eq!(decide_action(&on(&[], &[Zoom]), Zoom, g), Ignore, "never beats busy: {g:?}");
            assert_eq!(decide_action(&off, Zoom, g), Ignore, "off beats busy: {g:?}");
            assert_eq!(decide_action(&unseen, Zoom, g), Ignore, "unseen notice beats busy: {g:?}");
        }
    }

    #[test]
    fn every_combination_obeys_the_gates() {
        for bits in 0..64u8 {
            let b = |i: u8| bits & (1 << i) != 0;
            for app in [MeetingApp::Teams, MeetingApp::Zoom, MeetingApp::Meet] {
                let s = Settings {
                    meeting_detect: b(0),
                    meeting_notice_seen: b(1),
                    meeting_auto: if b(2) { vec![app] } else { vec![] },
                    meeting_never: if b(3) { vec![app] } else { vec![] },
                    ..Settings::default()
                };
                for g in [IDLE, BUSY[0], BUSY[1], BUSY[2], BUSY[3]] {
                    let a = decide_action(&s, app, Gui { exporting: g.exporting || b(4), busy: g.busy || b(5), ..g });
                    if !b(0) || !b(1) || b(3) {
                        assert_eq!(a, Ignore, "{bits:06b} {app:?}");
                    }
                    if a == Prompt || a == AutoStart {
                        assert!(!g.recording && !g.busy && !g.exporting && !g.agent_job && !b(4) && !b(5), "acted while blocked {bits:06b} {g:?}");
                    }
                }
            }
        }
    }
}

/// Real `pactl -f json list source-outputs` / `list clients` output (Fedora 45, PipeWire 1.6.12): pw-record, parec,
/// headless Chrome and headless Firefox, each recording the microphone.
mod streams {
    use recorder::meeting::{detect, linux::captures, Capture, MeetingApp, Proc, Sources, Win};

    const OUT: &str = include_str!("fixtures/meeting/source-outputs.json");
    const CLIENTS: &str = include_str!("fixtures/meeting/clients.json");

    fn real() -> Vec<Capture> {
        captures(OUT, || CLIENTS.to_string())
    }

    #[test]
    fn real_streams_name_their_binary_and_pid() {
        let got: Vec<(u32, String)> = real().into_iter().map(|c| (c.pid, c.name)).collect();
        // the native pw-record stream carries no process properties: they come from its client
        let want = [(20276, "pw-cat"), (20277, "pacat"), (20507, "chrome"), (20285, "firefox")];
        assert_eq!(got, want.map(|(p, n)| (p, n.to_string())));
    }

    #[test]
    fn corked_and_monitor_streams_are_not_the_microphone() {
        let one = |extra: &str, corked: bool| {
            format!(r#"[{{"client":"1","corked":{corked},"properties":{{"application.process.binary":"zoom","application.process.id":"7"{extra}}}}}]"#)
        };
        let n = |s: String| captures(&s, String::new).len();
        assert_eq!(n(one("", false)), 1);
        assert_eq!(n(one("", true)), 0);
        assert_eq!(n(one(r#","stream.monitor":"true""#, false)), 0);
        assert_eq!(n(one(r#","stream.capture.sink":"true""#, false)), 0);
        assert!(captures("not json", String::new).is_empty());
    }

    struct S(Vec<(&'static str, u32)>);
    impl Sources for S {
        fn mic_users(&self) -> Vec<recorder::meeting::MicUser> {
            Vec::new()
        }
        fn processes(&self) -> Vec<Proc> {
            Vec::new()
        }
        fn windows(&self) -> Vec<Win> {
            Vec::new()
        }
        fn captures(&self) -> Option<Vec<Capture>> {
            Some(self.0.iter().map(|&(n, pid)| Capture { pid, name: n.into() }).collect())
        }
    }

    #[test]
    fn capturing_apps_map_to_meetings() {
        use MeetingApp::*;
        for (name, app) in [
            ("zoom", Some(Zoom)),
            ("us.zoom.xos", Some(Zoom)),
            ("teams", Some(Teams)),
            ("teams-for-linux", Some(Teams)),
            ("rusty-teams-0.11.0-linux-x86_64", Some(Teams)),
            ("com.microsoft.teams2", Some(Teams)),
            ("org.rusty-teams.teams", Some(Teams)),
            ("chrome", Some(Meet)),
            ("chromium-browser", Some(Meet)),
            ("msedge", Some(Meet)),
            ("firefox", Some(Meet)),
            ("com.google.Chrome.helper", Some(Meet)),
            ("com.apple.WebKit.GPU", Some(Meet)),
            ("pw-cat", None),
            ("pacat", None),
            ("com.google.Chromecast", None),
            ("zoomer", None),
        ] {
            assert_eq!(detect(&S(vec![(name, 5)])).map(|m| (m.app, m.pid, m.hwnd)), app.map(|a| (a, 5, None)), "{name}");
        }
    }

    #[test]
    fn teams_beats_zoom_beats_browser() {
        let app = |v| detect(&S(v)).map(|m| m.app);
        assert_eq!(app(vec![("chrome", 1), ("zoom", 2), ("teams", 3)]), Some(MeetingApp::Teams));
        assert_eq!(app(vec![("chrome", 1), ("zoom", 2)]), Some(MeetingApp::Zoom));
    }
}

/// Windows: the release file name of rusty-teams, and the pid of the Teams client that holds the mic.
mod windows_teams {
    use recorder::meeting::{detect, MeetingApp, MicUser, Proc, Sources, Win};

    struct S(&'static str);
    impl Sources for S {
        fn mic_users(&self) -> Vec<MicUser> {
            vec![MicUser { key: self.0.into(), in_use: true }]
        }
        fn processes(&self) -> Vec<Proc> {
            vec![Proc { pid: 1, exe: "ms-teams.exe".into() }, Proc { pid: 2, exe: "Rusty-Teams-0.11.0-windows-amd64.exe".into() }]
        }
        fn windows(&self) -> Vec<Win> {
            vec![Win { pid: 1, title: "a".into(), hwnd: 10 }, Win { pid: 2, title: "b".into(), hwnd: 20 }]
        }
    }

    #[test]
    fn rusty_teams_release_name_is_teams_and_keeps_its_own_pid() {
        let m = detect(&S(r"C:#x#rusty-teams-0.11.0-windows-amd64.exe")).unwrap();
        assert_eq!((m.app, m.pid, m.hwnd), (MeetingApp::Teams, 2, Some(20)));
        assert_eq!(detect(&S("MSTeams_8wekyb3d8bbwe")).map(|m| m.pid), Some(1));
    }
}
