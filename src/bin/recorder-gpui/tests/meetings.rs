//! Meeting detection with fake sources and a fake strip: nothing is captured and no window but the test's.

use std::{
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

use gpui::{px, size, TestAppContext};
use recorder::app::{
    indicator, meeting,
    record::{testkit::engine, Ctx},
};
use recorder::meeting::{MeetingApp, MicUser, Proc, Sources, Win};
use recorder::settings::Settings;

use super::Ui;
use crate::{host, meetings, state::Page};

#[derive(Default)]
struct Teams {
    on: AtomicBool,
    looked: AtomicUsize,
}

impl Sources for Teams {
    fn mic_users(&self) -> Vec<MicUser> {
        self.looked.fetch_add(1, Ordering::SeqCst);
        let user = MicUser { key: "MSTeams_8wekyb3d8bbwe".into(), in_use: true };
        self.on.load(Ordering::SeqCst).then_some(user).into_iter().collect()
    }
    fn processes(&self) -> Vec<Proc> {
        vec![Proc { pid: 10, exe: "ms-teams.exe".into() }]
    }
    fn windows(&self) -> Vec<Win> {
        vec![Win { pid: 10, hwnd: 100, title: "Meeting in General | Microsoft Teams".into() }]
    }
}

fn open<'a>(cx: &'a mut TestAppContext, tag: &str, settings: Settings) -> (Ui<'a>, Arc<Teams>) {
    let mut ui = Ui::new(cx, tag, settings);
    let src = Arc::new(Teams::default());
    let state = ui.fx.state.clone();
    let fake = src.clone();
    ui.cx.update(|_, cx| {
        state.update(cx, |s, _| {
            s.meetings.src = fake;
        });
        indicator::fake::install();
        host::start_loops(state.clone(), cx);
        meetings::start(&state, cx);
    });
    // the whole page without scrolling
    ui.cx.simulate_resize(size(px(720.), px(1000.)));
    ui.set(|s, cx| {
        s.page = Page::Meetings;
        cx.notify();
    });
    (ui, src)
}

fn detecting() -> Settings {
    Settings { meeting_detect: true, meeting_notice_seen: true, ..Settings::default() }
}

/// Lets `n` polls and their workers finish.
fn polls(ui: &mut Ui, n: usize) {
    for _ in 0..n {
        ui.cx.executor().advance_clock(meeting::POLL);
        for _ in 0..10 {
            std::thread::sleep(Duration::from_millis(3));
            ui.cx.executor().advance_clock(Duration::from_millis(25));
            ui.cx.run_until_parked();
        }
    }
}

fn prompted(ui: &mut Ui, src: &Teams) {
    src.on.store(true, Ordering::SeqCst);
    for _ in 0..8 {
        polls(ui, 1);
        if ui.get(|s| s.meetings.prompt.is_some()) {
            return;
        }
    }
    panic!("no prompt");
}

#[gpui::test]
fn detection_off_never_polls_and_the_choices_are_disabled(cx: &mut TestAppContext) {
    let (mut ui, src) = open(cx, "meet-off", Settings::default());
    polls(&mut ui, 3);
    assert_eq!(src.looked.load(Ordering::SeqCst), 0);
    ui.click("meeting-teams");
    ui.keys("down enter");
    assert_eq!(ui.get(|s| s.controls.meeting_teams_index), 0);
}

#[gpui::test]
fn notice_ok_saves_that_it_was_seen(cx: &mut TestAppContext) {
    let (mut ui, _src) = open(cx, "meet-notice", Settings::default());
    ui.click("meeting-detect");
    ui.at("meeting-notice");
    ui.click("notice-ok");
    assert!(ui.cx.debug_bounds("meeting-notice").is_none());
    let saved = ui.saved();
    assert!(saved.meeting_notice_seen && saved.meeting_detect);
}

#[gpui::test]
fn picks_are_saved(cx: &mut TestAppContext) {
    let (mut ui, _src) = open(cx, "meet-pick", detecting());
    ui.click("meeting-zoom");
    ui.keys("down down enter");
    assert_eq!(ui.saved().meeting_never, [MeetingApp::Zoom]);
}

#[gpui::test]
fn prompt_takes_no_focus_and_keys_wait_until_armed(cx: &mut TestAppContext) {
    let (mut ui, src) = open(cx, "meet-prompt", detecting());
    prompted(&mut ui, &src);
    ui.at("meeting-prompt");
    // the same prompt again, freshly opened
    for app in [None, Some(MeetingApp::Teams)] {
        ui.set(|s, cx| {
            s.meetings.prompt = app;
            s.meetings.armed = false;
            cx.notify();
        });
    }
    ui.press("enter");
    assert!(ui.get(|s| s.meetings.prompt.is_some()), "nothing has the focus");
    ui.keys("tab");
    let focused = |ui: &mut Ui| ui.cx.update(|window, cx| window.focused(cx).is_some());
    assert!(focused(&mut ui), "tab moved the focus");
    ui.press("enter space");
    assert!(ui.get(|s| s.meetings.prompt.is_some()), "too early");
    ui.cx.executor().advance_clock(meetings::PROMPT_ARM + Duration::from_millis(100));
    ui.cx.run_until_parked();
    ui.press("enter");
    assert!(ui.get(|s| s.meetings.prompt.is_none() && !s.recording), "the first Tab landed on Not now");
}

#[gpui::test]
fn never_saves_and_does_not_prompt_again(cx: &mut TestAppContext) {
    let (mut ui, src) = open(cx, "meet-never", detecting());
    ui.set(|s, _| s.rec = Ctx::with_engine(engine().0, |h| h.persist()));
    prompted(&mut ui, &src);
    ui.click("meeting-never");
    assert_eq!(ui.saved().meeting_never, [MeetingApp::Teams]);
    src.on.store(false, Ordering::SeqCst);
    polls(&mut ui, 8);
    src.on.store(true, Ordering::SeqCst);
    polls(&mut ui, 5);
    assert!(ui.get(|s| s.meetings.prompt.is_none()));
}

#[gpui::test]
fn record_on_the_prompt_starts_with_the_strip_and_its_stop_stops(cx: &mut TestAppContext) {
    let (mut ui, src) = open(cx, "meet-record", detecting());
    prompted(&mut ui, &src);
    ui.click("meeting-record");
    for _ in 0..200 {
        if ui.get(|s| s.recording && !s.busy) {
            break;
        }
        polls(&mut ui, 1);
    }
    assert!(ui.get(|s| s.recording), "{}", ui.get(|s| s.status.to_string()));
    assert!(indicator::is_shown());
    indicator::fake::press_stop();
    for _ in 0..200 {
        if ui.get(|s| !s.recording && !s.busy) {
            break;
        }
        polls(&mut ui, 1);
    }
    assert!(ui.get(|s| !s.recording));
    indicator::hide();
}

#[gpui::test]
fn banner_is_dismissed_by_keyboard_and_stays_away(cx: &mut TestAppContext) {
    let (mut ui, _src) = open(cx, "meet-banner", detecting());
    ui.set(|s, cx| {
        s.meetings.warning = Some("Teams may be blocking screen capture".into());
        cx.notify();
    });
    // Dismiss' own handle, from a press that is never released
    let dismiss = ui.at("capture-dismiss").center();
    ui.cx.simulate_mouse_down(dismiss, gpui::MouseButton::Left, gpui::Modifiers::default());
    let dismiss = ui.cx.update(|window, cx| window.focused(cx));
    ui.cx.simulate_mouse_up(gpui::point(gpui::px(1.), gpui::px(1.)), gpui::MouseButton::Left, gpui::Modifiers::default());
    ui.cx.update(|window, cx| window.blur(cx));
    ui.cx.run_until_parked();
    // Enter only there: on the way are the toolbar's buttons, which record and open dialogs
    for _ in 0..30 {
        ui.press("tab");
        if ui.cx.update(|window, cx| window.focused(cx)) == dismiss {
            ui.press("enter");
            break;
        }
    }
    assert!(ui.cx.debug_bounds("capture-banner").is_none());
}

#[gpui::test]
fn tab_and_arrows_cycle_the_prompts_three_buttons(cx: &mut TestAppContext) {
    let (mut ui, src) = open(cx, "meet-cycle", detecting());
    for keys in [
        "tab tab tab tab",
        "tab right right right",
        "tab left left left",
        "tab shift-tab shift-tab shift-tab",
    ] {
        ui.set(|s, cx| {
            s.meetings.prompt = None;
            cx.notify();
        });
        src.on.store(false, Ordering::SeqCst);
        // the last round's button keeps the focus handle; start each round from nowhere
        ui.cx.update(|window, cx| window.blur(cx));
        ui.set(|s, cx| {
            s.meetings.prompt = Some(MeetingApp::Teams);
            s.meetings.armed = true;
            cx.notify();
        });
        ui.press(keys);
        ui.press("enter");
        assert!(ui.get(|s| s.meetings.prompt.is_none() && !s.recording), "{keys} did not come back to Not now");
    }
}
