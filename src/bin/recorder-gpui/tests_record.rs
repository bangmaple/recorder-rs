//! Recording, screenshots, Home, shortcuts, the command socket and the window lifecycle, against a fake recorder.

use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{px, size, Modifiers, TestAppContext};
use recorder::app::{
    record::{
        start_from, testkit, toggle, Ctx, Origin, StartFn,
        testkit::{Counts, TempDir},
    },
};
use recorder::engine::Recorder;
use recorder::settings::{AfterRecord, AudioSource, RecordMode, Settings};

use super::Ui;
use crate::{
    host::{self, with_host},
    state::{AppState, Page},
};

/// The shell with the worker channel running, a counting fake recorder and an output folder of its own.
fn rec_ui<'a>(cx: &'a mut TestAppContext, tag: &str, settings: Settings) -> (Ui<'a>, Counts, TempDir) {
    let out = TempDir::new(tag);
    let settings = Settings {
        output_dir: out.0.clone(),
        ..settings
    };
    cx.executor().allow_parking();
    let mut ui = Ui::new(cx, tag, settings);
    let (start, counts) = testkit::engine();
    ui.set(|s, _| s.rec = Ctx::with_engine(start, testkit::no_persist));
    let state = ui.fx.state.clone();
    ui.cx.update(|_, cx| host::start_loops(state, cx));
    (ui, counts, out)
}

/// Lets the workers and the UI timers run until `done`, at most 5 s.
#[track_caller]
fn pump(ui: &mut Ui, what: &str, done: impl Fn(&AppState) -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        ui.cx.executor().advance_clock(Duration::from_millis(20));
        ui.cx.run_until_parked();
        if ui.get(&done) {
            return;
        }
        assert!(Instant::now() < end, "timed out: {what}; status {}", ui.get(|s| s.status.clone()));
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn settled(s: &AppState) -> bool {
    !s.busy
}

fn press_rec(ui: &mut Ui, recording: bool) {
    ui.click("rec");
    pump(ui, "rec", |s| settled(s) && s.recording == recording);
}

#[gpui::test]
fn rec_starts_ticks_pauses_and_stops(cx: &mut TestAppContext) {
    let (mut ui, counts, _out) = rec_ui(cx, "rec", Settings::default());
    assert!(ui.cx.debug_bounds("meter-l").is_none());
    press_rec(&mut ui, true);
    assert!(ui.get(|s| s.status.starts_with("Recording ")), "{}", ui.get(|s| s.status.clone()));
    ui.set(|s, _| s.elapsed = "preset".into());
    pump(&mut ui, "tick", |s| s.elapsed.as_ref() != "preset");
    ui.click("pause");
    pump(&mut ui, "pause", |s| settled(s) && s.paused);
    ui.click("pause");
    pump(&mut ui, "resume", |s| settled(s) && !s.paused);
    press_rec(&mut ui, false);
    assert_eq!((counts.starts(), counts.stops()), (1, 1));
    // pause does nothing while idle
    ui.click("pause");
    assert!(!ui.get(|s| s.busy || s.paused));
}

struct Dead;
impl Recorder for Dead {
    fn stop(self: Box<Self>) -> Result<(), String> {
        Ok(())
    }
    fn alive(&self) -> bool {
        false
    }
    fn info(&self) -> String {
        "dead".into()
    }
}

#[gpui::test]
fn the_tick_stops_a_dead_capture_and_an_expired_one(cx: &mut TestAppContext) {
    let (mut ui, counts, _out) = rec_ui(cx, "tick", Settings::default());
    let state = ui.fx.state.clone();
    ui.cx.update(|_, cx| {
        with_host(&state, cx, |h, c| {
            start_from(h, c, Origin::User, None, Some(0), None).expect("start")
        })
    });
    pump(&mut ui, "max_seconds", |s| settled(s) && !s.recording && s.status.starts_with("Saved"));
    assert_eq!(counts.stops(), 1);

    let dead: StartFn = Arc::new(|_, _| Ok(Box::new(Dead) as Box<dyn Recorder>));
    ui.set(|s, _| {
        s.rec = Ctx::with_engine(dead, testkit::no_persist);
        s.status = "".into();
    });
    ui.cx.update(|_, cx| with_host(&state, cx, |h, c| toggle(h, c)));
    pump(&mut ui, "dead", |s| settled(s) && !s.recording && s.status.starts_with("Saved"));
}

#[gpui::test]
fn typed_overlay_text_is_used_by_a_shortcut_start(cx: &mut TestAppContext) {
    let (mut ui, counts, _out) = rec_ui(cx, "draft", Settings::default());
    ui.set(|s, _| s.overlay_draft = Some("live".into()));
    // no window: review focus 4
    ui.cx.update(|window, _| window.remove_window());
    let state = ui.fx.state.clone();
    ui.cx.cx.update(|cx| with_host(&state, cx, |h, c| toggle(h, c)));
    pump_app(ui.cx.cx.clone(), &state, |s| s.recording);
    assert_eq!(counts.last_settings().expect("started").overlay_text, "live");
    assert_eq!(state.read_with(&ui.cx.cx, |s, _| s.controls.overlay_text.clone()), "live");
}

/// `pump` once the window is gone.
#[track_caller]
fn pump_app(mut cx: TestAppContext, state: &gpui::Entity<AppState>, done: impl Fn(&AppState) -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        cx.executor().advance_clock(Duration::from_millis(20));
        cx.run_until_parked();
        if state.read_with(&cx, |s, _| done(s)) {
            return;
        }
        assert!(Instant::now() < end, "timed out");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[gpui::test]
fn the_meters_show_only_while_recording_audio(cx: &mut TestAppContext) {
    let (mut ui, _counts, _out) = rec_ui(cx, "meter", Settings {
        record_mode: RecordMode::Audio,
        audio: AudioSource::System,
        ..Settings::default()
    });
    press_rec(&mut ui, true);
    pump(&mut ui, "meter on", |s| s.meter.is_some());
    ui.set(|s, _| s.meter = Some((0.7, 0.4)));
    assert_eq!(ui.at("meter-l").size.width, px(84.));
    assert_eq!(ui.at("meter-r").size.width, px(48.));
    assert_eq!(ui.at("summary").origin.x, px(148.));
    press_rec(&mut ui, false);
    pump(&mut ui, "meter off", |s| s.meter.is_none());
    assert!(ui.cx.debug_bounds("meter-l").is_none());
}

#[gpui::test]
fn the_camera_button_saves_a_shot_and_shift_picks_a_region(cx: &mut TestAppContext) {
    let (mut ui, _counts, out) = rec_ui(cx, "shot", Settings::default());
    ui.click("shot");
    pump(&mut ui, "shot", |s| s.status.starts_with("Screenshot saved "));
    assert_eq!(std::fs::read_dir(&out.0).expect("folder").count(), 1);
    // no selector yet: the region path ends in the default refusal
    let at = ui.at("shot").center();
    ui.cx.simulate_click(at, Modifiers::shift());
    ui.cx.run_until_parked();
    assert_eq!(ui.get(|s| s.status.to_string()), "Screenshot failed");
}

#[gpui::test]
fn an_installing_update_blocks_a_start(cx: &mut TestAppContext) {
    let (mut ui, counts, _out) = rec_ui(cx, "gate", Settings::default());
    ui.set(|s, _| s.update_blocked = Some("Updating"));
    ui.click("rec");
    assert_eq!(ui.get(|s| (s.recording, s.busy, s.status.to_string())), (false, false, "Updating".into()));
    assert_eq!(counts.starts(), 0);
}

fn play_fails(_: &std::path::Path) -> Result<(), usize> {
    Err(31)
}

#[gpui::test]
fn after_record_play_reports_a_player_that_did_not_start(cx: &mut TestAppContext) {
    let (mut ui, _counts, _out) = rec_ui(cx, "play", Settings {
        after_record: AfterRecord::Play,
        ..Settings::default()
    });
    ui.set(|s, _| s.sys.play = play_fails);
    press_rec(&mut ui, true);
    press_rec(&mut ui, false);
    pump(&mut ui, "play", |s| s.status.ends_with("auto-play failed (ShellExecute code 31)"));
}

#[gpui::test]
fn game_mode_has_nothing_to_record_yet(cx: &mut TestAppContext) {
    let (mut ui, counts, _out) = rec_ui(cx, "game", Settings {
        record_mode: RecordMode::Game,
        ..Settings::default()
    });
    ui.click("rec");
    assert_eq!(ui.get(|s| s.status.to_string()), "Choose what to record first");
    assert_eq!(counts.starts(), 0);
}
