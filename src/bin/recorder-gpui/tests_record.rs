//! Recording, screenshots, Home, shortcuts, the command socket and the window lifecycle, against a fake recorder.

use std::{
    time::{Duration, Instant},
};

use gpui::TestAppContext;
use recorder::app::{
    record::{
        testkit, toggle, Ctx,
        testkit::{Counts, TempDir},
    },
};
use recorder::settings::Settings;

use super::Ui;
use crate::{
    host::{self, with_host},
    state::AppState,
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

