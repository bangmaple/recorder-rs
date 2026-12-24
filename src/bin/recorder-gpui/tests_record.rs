//! Recording, screenshots, Home, shortcuts, the command socket and the window lifecycle, against a fake recorder.

use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{px, size, Modifiers, TestAppContext};
use recorder::app::{
    cli::Cmd,
    hotkey::HotAction,
    indicator,
    meeting::{prompt_text, MeetingHost},
    record::{
        start_from, testkit, toggle, Ctx, Host as _, Origin, StartFn,
        testkit::{Counts, TempDir},
    },
};
use recorder::engine::Recorder;
use recorder::i18n::Lang;
use recorder::meeting::MeetingApp;
use recorder::platform::caps::{Capability, Support};
use recorder::settings::{AfterRecord, AudioSource, RecordMode, Settings, UiMode};

use super::Ui;
use crate::{
    host::{self, with_host},
    lifecycle, shortcuts,
    state::{AppState, Page},
    theme,
};

pub(super) fn no(_: Capability) -> Support {
    Support::No("not on this system")
}

/// The shell with the worker channel running, a counting fake recorder and an output folder of its own.
pub(super) fn rec_ui<'a>(cx: &'a mut TestAppContext, tag: &str, settings: Settings) -> (Ui<'a>, Counts, TempDir) {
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
pub(super) fn pump(ui: &mut Ui, what: &str, done: impl Fn(&AppState) -> bool) {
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

pub(super) fn press_rec(ui: &mut Ui, recording: bool) {
    ui.click("rec");
    pump(ui, "rec", |s| settled(s) && s.recording == recording);
}

pub(super) fn run(ui: &mut Ui, action: HotAction) {
    let state = ui.fx.state.clone();
    ui.cx.update(|_, cx| shortcuts::run_action(&state, action, cx));
    ui.cx.run_until_parked();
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
    // the fake recorder writes no file for the editor to open
    let (mut ui, counts, _out) = rec_ui(cx, "tick", Settings {
        after_record: AfterRecord::Nothing,
        ..Settings::default()
    });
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
fn pump_app(cx: TestAppContext, state: &gpui::Entity<AppState>, done: impl Fn(&AppState) -> bool) {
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
    // Shift: the area selector, here one that is cancelled, so no second file
    recorder::app::area_select::fake::install(None);
    let at = ui.at("shot").center();
    ui.cx.simulate_click(at, Modifiers::shift());
    ui.cx.run_until_parked();
    let opened = recorder::app::area_select::fake::OPENED.with(|o| o.borrow().clone());
    assert_eq!(opened, [recorder::app::area_select::Purpose::Shot]);
    assert_eq!(std::fs::read_dir(&out.0).expect("folder").count(), 1);
}

#[gpui::test]
fn a_blocked_region_shot_says_why(cx: &mut TestAppContext) {
    let (mut ui, _counts, _out) = rec_ui(cx, "blocked", Settings::default());
    ui.set(|s, _| {
        s.reasons = recorder::app::caps::Reasons::new(no);
    });
    let why = ui.get(|s| s.reasons.get(Capability::RegionScreenshot).to_string());
    run(&mut ui, HotAction::RegionShot);
    assert_eq!(ui.get(|s| s.status.to_string()), why);
}

#[gpui::test]
fn an_installing_update_blocks_a_start(cx: &mut TestAppContext) {
    let (mut ui, counts, _out) = rec_ui(cx, "gate", Settings::default());
    ui.set(|s, _| s.update_blocked = Some("Updating"));
    ui.click("rec");
    assert_eq!(ui.get(|s| (s.recording, s.busy, s.status.to_string())), (false, false, "Updating".into()));
    assert_eq!(counts.starts(), 0);
}

#[gpui::test]
fn every_shortcut_reaches_the_workflow(cx: &mut TestAppContext) {
    let (mut ui, counts, _out) = rec_ui(cx, "keys", Settings::default());
    run(&mut ui, HotAction::Record);
    pump(&mut ui, "start", |s| settled(s) && s.recording);
    run(&mut ui, HotAction::Pause);
    pump(&mut ui, "pause", |s| settled(s) && s.paused);
    run(&mut ui, HotAction::Shot);
    pump(&mut ui, "shot", |s| s.status.starts_with("Screenshot saved "));
    run(&mut ui, HotAction::Record);
    pump(&mut ui, "stop", |s| settled(s) && !s.recording);
    assert_eq!((counts.starts(), counts.stops()), (1, 1));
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
    pump(&mut ui, "play", |s| s.status.ends_with("auto-play failed: no app could open it"));
}

#[gpui::test]
fn rec_in_game_mode_with_no_game_running_shows_the_games_page(cx: &mut TestAppContext) {
    let (mut ui, counts, _out) = rec_ui(cx, "game", Settings {
        record_mode: RecordMode::Game,
        ..Settings::default()
    });
    ui.click("rec");
    pump(&mut ui, "games page", |s| s.page == Page::Games);
    assert_eq!(counts.starts(), 0);
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn select_screen_runs_the_portal_off_the_ui_thread_and_reports(cx: &mut TestAppContext) {
    let (mut ui, _counts, _out) = rec_ui(cx, "portal", Settings::default());
    ui.set(|s, _| {
        s.page = Page::General;
        s.portal_available = true;
        s.sys.authorize = || Err("cancelled by the user".into());
    });
    ui.cx.simulate_resize(size(px(720.), px(1400.)));
    ui.cx.run_until_parked();
    ui.click("select-screen");
    assert!(ui.get(|s| s.busy), "busy at once");
    pump(&mut ui, "portal", |s| settled(s) && s.status.as_ref() == "cancelled by the user");
    press_rec(&mut ui, true);
    ui.set(|s, _| s.status = "kept".into());
    ui.click("select-screen");
    assert_eq!(ui.get(|s| (s.busy, s.status.to_string())), (false, "kept".into()));
}

#[gpui::test]
fn home_tiles_pick_the_mode(cx: &mut TestAppContext) {
    let mut ui = Ui::new(cx, "tiles", Settings::default());
    for (tile, mode, last) in [("tile-0", 0, 0), ("tile-2", 2, 2), ("tile-5", 5, 2), ("tile-1", 1, 1)] {
        ui.click(tile);
        assert_eq!(ui.get(|s| (s.controls.record_mode, s.last_screen_mode)), (mode, last), "{tile}");
    }
    ui.click("tile-4");
    assert_eq!(ui.get(|s| (s.controls.record_mode, s.page)), (4, Page::Games));
}

#[gpui::test]
fn a_tile_with_a_reason_cannot_be_picked(cx: &mut TestAppContext) {
    let mut ui = Ui::new(cx, "tiles-off", Settings::default());
    ui.set(|s, _| s.reasons = recorder::app::caps::Reasons::new(no));
    let before = ui.get(|s| s.controls.record_mode);
    for tile in ["tile-0", "tile-2", "tile-3", "tile-4"] {
        ui.click(tile);
    }
    assert_eq!(ui.get(|s| (s.controls.record_mode, s.page)), (before, Page::Home));
    assert!(ui.hover_shows("tile-3", "hint"));
}

#[gpui::test]
fn home_tabs_switch_wrap_and_lock_while_busy(cx: &mut TestAppContext) {
    let mut ui = Ui::new(cx, "tabs", Settings::default());
    ui.click("tab-3");
    assert_eq!(ui.get(|s| s.home_tab), 3);
    assert!(ui.cx.debug_bounds("tile-0").is_none(), "only Get Started has content");
    ui.cx.simulate_keystrokes("right");
    assert_eq!(ui.get(|s| s.home_tab), 0);
    ui.cx.simulate_keystrokes("left");
    assert_eq!(ui.get(|s| s.home_tab), 3);
    ui.set(|s, _| s.busy = true);
    ui.click("tab-1");
    ui.cx.simulate_keystrokes("right");
    assert_eq!(ui.get(|s| s.home_tab), 3);
}

#[gpui::test]
fn home_fits_the_window_at_both_sizes(cx: &mut TestAppContext) {
    let mut ui = Ui::new(cx, "fit", Settings::default());
    for (w, h) in [(640., 480.), (720., 520.)] {
        ui.cx.simulate_resize(size(px(w), px(h)));
        ui.cx.run_until_parked();
        let (caption, rec) = (ui.at("caption"), ui.at("rec"));
        assert!(caption.bottom() <= px(h), "{w}x{h}: caption ends at {:?}", caption.bottom());
        assert!(rec.right() <= px(w), "{w}x{h}");
        for tile in ["tile-0", "tile-5"] {
            let b = ui.at(tile);
            assert!(b.right() <= px(w) && b.bottom() <= caption.top() && b.size.height >= px(80.), "{w}x{h} {tile}: {b:?}");
        }
    }
}

#[cfg(unix)]
#[gpui::test]
fn socket_commands_drive_the_app_without_a_window(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt;
    let (ui, counts, out) = rec_ui(cx, "sock", Settings::default());
    std::fs::set_permissions(&out.0, std::fs::Permissions::from_mode(0o700)).expect("mode");
    let name = out.0.join("ui.sock").to_string_lossy().into_owned();
    let state = ui.fx.state.clone();
    ui.cx.update(|window, _| window.remove_window());
    let app = ui.cx.cx.clone();
    let _server = app
        .update(|cx| crate::local_ctl::serve(&state, &name, cx))
        .expect("serve");
    let call = |cmd: Cmd| {
        let n = name.clone();
        let h = std::thread::spawn(move || {
            recorder::control::pipe::call_local(&n, &recorder::app::cli::request(cmd), Duration::from_secs(10))
        });
        let cx = app.clone();
        while !h.is_finished() {
            cx.executor().advance_clock(Duration::from_millis(20));
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(2));
        }
        h.join().expect("client").expect("reply")
    };
    let idle = call(Cmd::Pause);
    assert!(idle.starts_with(r#"{"Err""#), "nothing records, so the pause is refused: {idle}");
    assert_eq!(call(Cmd::Toggle), r#"{"Ok":"toggle requested"}"#);
    pump_app(app.clone(), &state, |s| !s.busy && s.recording);
    assert_eq!(call(Cmd::Pause), r#"{"Ok":"pause requested"}"#);
    pump_app(app.clone(), &state, |s| !s.busy && s.paused);
    assert!(call(Cmd::Status).contains(r#"\"recording\":true"#));
    assert_eq!(call(Cmd::Screenshot), r#"{"Ok":"screenshot requested"}"#);
    pump_app(app.clone(), &state, |s| s.status.starts_with("Screenshot saved "));
    assert_eq!(counts.starts(), 1);
}

#[cfg(unix)]
#[gpui::test]
fn a_second_launch_brings_the_window_back_instead_of_opening_another_app(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt;
    let (ui, counts, out) = rec_ui(cx, "show", Settings::default());
    std::fs::set_permissions(&out.0, std::fs::Permissions::from_mode(0o700)).expect("mode");
    let name = out.0.join("ui.sock").to_string_lossy().into_owned();
    let state = ui.fx.state.clone();
    ui.cx.update(|_, cx| lifecycle::wire(&state, cx));
    ui.cx.update(|window, _| window.remove_window());
    let app = ui.cx.cx.clone();
    app.run_until_parked();
    let _server = app.update(|cx| crate::local_ctl::serve(&state, &name, cx)).expect("serve");
    let n = name.clone();
    // the frame a second launch sends
    let h = std::thread::spawn(move || recorder::control::pipe::call_local(&n, r#"{"cmd":"show"}"#, Duration::from_secs(10)));
    while !h.is_finished() {
        app.executor().advance_clock(Duration::from_millis(20));
        app.run_until_parked();
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(h.join().expect("client").expect("reply"), r#"{"Ok":"show requested"}"#);
    pump_app(app.clone(), &state, |s| s.window.is_some() && !s.opening);
    assert_eq!(app.update(|cx| cx.windows().len()), 1);
    assert_eq!(counts.starts(), 0);
}

#[cfg(unix)]
#[test]
fn the_command_socket_is_this_apps_own() {
    super::app_names();
    if std::env::var_os("XDG_RUNTIME_DIR").is_some() {
        let name = recorder::control::pipe::ui_socket_name().expect("name");
        assert!(name.ends_with("recorder-gpui-test/ui.sock"), "{name}");
    }
}

#[gpui::test]
fn closing_keeps_recording_and_show_reopens_one_window(cx: &mut TestAppContext) {
    let (mut ui, counts, _out) = rec_ui(cx, "reopen", Settings::default());
    let state = ui.fx.state.clone();
    ui.cx.update(|_, cx| lifecycle::wire(&state, cx));
    ui.set(|s, _| s.page = Page::Audio);
    let windows_before = ui.cx.update(|_, cx| cx.windows().len());
    // closed while the start is in flight
    ui.cx.update(|_, cx| with_host(&state, cx, |h, c| toggle(h, c)));
    ui.cx.update(|window, _| window.remove_window());
    let mut app = ui.cx.cx.clone();
    pump_app(app.clone(), &state, |s| !s.busy && s.recording);
    state.update(&mut app, |s, _| s.elapsed = "preset".into());
    pump_app(app.clone(), &state, |s| s.elapsed.as_ref() != "preset");
    app.update(|cx| {
        lifecycle::show(&state, cx);
        lifecycle::show(&state, cx);
    });
    app.run_until_parked();
    app.update(|cx| lifecycle::show(&state, cx));
    app.run_until_parked();
    assert_eq!(app.update(|cx| cx.windows().len()), windows_before);
    state.read_with(&app, |s, _| {
        assert!(s.window.is_some() && !s.opening);
        assert_eq!((s.recording, s.page), (true, Page::Audio));
    });
    let window = state.read_with(&app, |s, _| s.window).expect("window");
    app.update(|cx| window.update(cx, |_, window, _| window.remove_window()))
        .expect("close");
    app.run_until_parked();
    assert!(state.read_with(&app, |s, _| s.window.is_none()));
    assert_eq!(counts.stops(), 0);
}

#[gpui::test]
fn quitting_finalises_a_recording_and_saves(cx: &mut TestAppContext) {
    for (tag, pause) in [("quit", false), ("quit-paused", true)] {
        let (mut ui, counts, _out) = rec_ui(&mut *cx, tag, Settings::default());
        press_rec(&mut ui, true);
        if pause {
            ui.click("pause");
            pump(&mut ui, "pause", |s| settled(s) && s.paused);
        }
        ui.set(|s, _| s.controls.out_dir = "/typed/never/committed".into());
        let state = ui.fx.state.clone();
        ui.cx.update(|_, cx| lifecycle::on_quit(&state, cx));
        assert_eq!(counts.stops(), 1, "{tag}");
        assert_eq!(ui.saved().output_dir, PathBuf::from("/typed/never/committed"));
    }
}

#[test]
fn without_a_tray_closing_the_window_quits() {
    assert!(matches!(lifecycle::quit_mode(false), gpui::QuitMode::LastWindowClosed));
    assert!(matches!(lifecycle::quit_mode(true), gpui::QuitMode::Explicit));
}

#[test]
fn home_renders_in_every_state_theme_size_and_language() {
    for (w, h) in [(720., 520.), (640., 480.)] {
        let (mut cx, window, fx) = super::shell_window_sized(w, h);
        for language in ["en", "fr"] {
            for (recording, paused) in [(false, false), (true, false), (true, true)] {
                for dark in [false, true] {
                    super::act(&mut cx, window, |cx| {
                        let lang = if language == "fr" { Lang::Fr } else { Lang::En };
                        crate::lang::apply(lang, cx);
                        theme::apply(cx, dark);
                        fx.state.update(cx, |s, cx| {
                            (s.recording, s.paused) = (recording, paused);
                            s.meter = recording.then_some((0.5, 0.5));
                            cx.notify();
                        });
                    });
                    let case = format!("{w}x{h} {language} recording={recording} paused={paused} dark={dark}");
                    let image = cx.capture_screenshot(window).expect("screenshot");
                    let first = *image.get_pixel(0, 0);
                    assert!(image.pixels().any(|p| *p != first), "{case}: blank");
                    // the round red button, on its right half so the label is not sampled
                    let red = image.pixels().filter(|p| p[0] > 180 && p[1] < 60 && p[2] < 60).count();
                    assert!(red > 500, "{case}: no record button in the window ({red})");
                }
            }
        }
        super::act(&mut cx, window, |cx| crate::lang::apply(Lang::En, cx));
    }
}

#[gpui::test]
fn closing_during_an_export_asks_first(cx: &mut TestAppContext) {
    let (mut ui, _counts, _out) = rec_ui(cx, "close-export", Settings::default());
    assert!(ui.cx.simulate_close(), "nothing runs: closes at once");
    ui.set(|s, _| s.ed.export.view.exporting = true);
    assert!(!ui.cx.simulate_close(), "an export runs: held back");
    ui.cx.simulate_prompt_answer("Keep exporting");
    ui.cx.run_until_parked();
    assert_eq!(ui.cx.update(|_, cx| cx.windows().len()), 1);
    assert!(!ui.cx.simulate_close());
    ui.cx.simulate_prompt_answer("Stop export and close");
    ui.cx.cx.run_until_parked();
    assert_eq!(ui.cx.cx.update(|cx| cx.windows().len()), 0);
}

#[gpui::test]
fn with_a_tray_the_export_goes_on_without_a_window(cx: &mut TestAppContext) {
    let (mut ui, _counts, _out) = rec_ui(cx, "close-tray", Settings::default());
    ui.set(|s, _| {
        s.ed.export.view.exporting = true;
        s.tray = true;
    });
    assert!(ui.cx.simulate_close());
}

#[gpui::test]
fn the_quit_key_closes_the_app_but_not_over_an_export(cx: &mut TestAppContext) {
    let (mut ui, _counts, _out) = rec_ui(cx, "quit-key", Settings::default());
    let state = ui.fx.state.clone();
    ui.cx.update(|window, cx| {
        state.update(cx, |s, _| s.window = window.window_handle().downcast());
        lifecycle::wire_quit_key(&state, cx);
    });
    ui.set(|s, _| s.ed.export.view.exporting = true);
    ui.cx.simulate_keystrokes("cmd-q");
    ui.cx.run_until_parked();
    assert!(ui.cx.has_pending_prompt(), "asks before quitting over an export");
}

thread_local! {
    static MINIMISED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static NOTIFIED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn minimised() -> usize {
    MINIMISED.with(std::cell::Cell::get)
}

/// The Simple panel in a window the app knows, counting minimise calls (the test window cannot minimise).
fn simple_rec<'a>(cx: &'a mut TestAppContext, tag: &str, settings: Settings) -> (Ui<'a>, Counts, TempDir) {
    // the fake recorder writes no file for the editor to open
    let settings = Settings { after_record: AfterRecord::Nothing, ..settings };
    let (mut ui, counts, out) = rec_ui(cx, tag, settings);
    watch_window(&mut ui);
    ui.set(|s, _| s.store.stash.ui_mode = UiMode::Simple);
    (ui, counts, out)
}

fn watch_window(ui: &mut Ui) {
    MINIMISED.with(|m| m.set(0));
    NOTIFIED.with(|n| n.borrow_mut().clear());
    let window = ui.cx.update(|window, _| window.window_handle().downcast());
    ui.set(|s, _| {
        s.window = window;
        s.sys.minimize = |_| MINIMISED.with(|m| m.set(m.get() + 1));
        s.sys.notify = |title, _| NOTIFIED.with(|n| n.borrow_mut().push(title.into()));
    });
}

fn active(ui: &mut Ui) -> bool {
    ui.cx.update(|window, _| window.is_window_active())
}

/// What the REC shortcut and the tray do: a start by the user, or a stop.
fn user_toggle(ui: &mut Ui) {
    let state = ui.fx.state.clone();
    ui.cx.update(|_, cx| with_host(&state, cx, |h, c| toggle(h, c)));
    ui.cx.run_until_parked();
}

#[gpui::test]
fn a_user_start_minimises_the_simple_panel(cx: &mut TestAppContext) {
    let (mut ui, _counts, _out) = simple_rec(cx, "mini-start", Settings::default());
    user_toggle(&mut ui);
    pump(&mut ui, "start", |s| settled(s) && s.recording);
    assert_eq!(minimised(), 1);
    assert!(ui.get(|s| s.minimized_for_record));
}

#[gpui::test]
fn stop_brings_the_panel_back_with_the_card(cx: &mut TestAppContext) {
    let (mut ui, _counts, out) = simple_rec(cx, "mini-stop", Settings::default());
    ui.cx.deactivate_window();
    user_toggle(&mut ui);
    pump(&mut ui, "start", |s| settled(s) && s.recording);
    assert!(!active(&mut ui));
    // a card is shown only for a file that exists
    let name = ui.get(|s| s.recording_name.to_string());
    std::fs::write(out.0.join(name), b"video").unwrap();
    user_toggle(&mut ui);
    pump(&mut ui, "stop", |s| settled(s) && !s.recording && s.finished.is_some());
    assert!(active(&mut ui));
    assert!(!ui.get(|s| s.minimized_for_record));
    assert_eq!(minimised(), 1);
}

#[gpui::test]
fn a_capture_that_dies_also_brings_it_back(cx: &mut TestAppContext) {
    let (mut ui, _counts, _out) = simple_rec(cx, "mini-dead", Settings::default());
    let dead: StartFn = Arc::new(|_, _| Ok(Box::new(Dead) as Box<dyn Recorder>));
    ui.set(|s, _| s.rec = Ctx::with_engine(dead, testkit::no_persist));
    ui.cx.deactivate_window();
    user_toggle(&mut ui);
    pump(&mut ui, "dead", |s| settled(s) && !s.recording && s.status.starts_with("Saved"));
    assert_eq!(minimised(), 1);
    assert!(active(&mut ui) && !ui.get(|s| s.minimized_for_record));
}

#[gpui::test]
fn no_minimise_for_advanced_peek_or_automatic_starts(cx: &mut TestAppContext) {
    let (mut ui, _counts, _out) = simple_rec(cx, "mini-no", Settings::default());
    let state = ui.fx.state.clone();
    let started = |ui: &mut Ui, origin| {
        ui.cx.update(|_, cx| with_host(&state, cx, |h, _| h.hook_started(&Settings::default(), origin)));
        ui.cx.run_until_parked();
        minimised()
    };
    for origin in [Origin::Meeting, Origin::Agent, Origin::Game] {
        assert_eq!(started(&mut ui, origin), 0, "{origin:?}");
    }
    ui.set(|s, _| s.peek = true);
    assert_eq!(started(&mut ui, Origin::User), 0, "peek");
    ui.set(|s, _| (s.peek, s.store.stash.ui_mode) = (false, UiMode::Advanced));
    assert_eq!(started(&mut ui, Origin::User), 0, "advanced");
}

#[gpui::test]
fn no_minimise_for_a_failed_start(cx: &mut TestAppContext) {
    let (mut ui, _counts, _out) = simple_rec(cx, "mini-fail", Settings::default());
    let fail: StartFn = Arc::new(|_, _| Err("no encoder".into()));
    ui.set(|s, _| s.rec = Ctx::with_engine(fail, testkit::no_persist));
    user_toggle(&mut ui);
    pump(&mut ui, "failed", |s| settled(s) && s.status.contains("no encoder"));
    assert_eq!(minimised(), 0);
}

#[gpui::test]
fn no_minimise_while_the_window_picker_is_open(cx: &mut TestAppContext) {
    let settings = Settings { record_mode: RecordMode::Window, ..Settings::default() };
    let (mut ui, counts, _out) = simple_rec(cx, "mini-picker", settings);
    user_toggle(&mut ui);
    assert!(ui.get(|s| !s.recording && !s.busy));
    assert_eq!((counts.starts(), minimised()), (0, 0));
}

#[gpui::test]
fn no_minimise_while_the_share_prompt_is_open(cx: &mut TestAppContext) {
    let (mut ui, _counts, _out) = simple_rec(cx, "mini-share", Settings::default());
    // the start worker sits in the desktop's dialog until the user answers
    let (answer, asked) = std::sync::mpsc::channel::<()>();
    let asked = std::sync::Mutex::new(asked);
    let (start, _) = testkit::engine();
    let shared: StartFn = Arc::new(move |s, c| {
        let _ = asked.lock().unwrap().recv();
        start(s, c)
    });
    ui.set(|s, _| s.rec = Ctx::with_engine(shared, testkit::no_persist));
    user_toggle(&mut ui);
    assert!(ui.get(|s| s.busy));
    assert_eq!(minimised(), 0);
    answer.send(()).unwrap();
    pump(&mut ui, "shared", |s| settled(s) && s.recording);
    assert_eq!(minimised(), 1);
}

#[gpui::test]
fn consent_and_meeting_prompts_activate_and_notify(cx: &mut TestAppContext) {
    let mut a = super::agents::agent(cx, "mini-prompts", false);
    watch_window(&mut a.ui);
    let notified = || NOTIFIED.with(|n| n.borrow().clone());
    a.ui.cx.deactivate_window();
    let _reply = a.ask(super::agents::start());
    assert!(active(&mut a.ui));
    let ui = &mut a.ui;
    let title = ui.get(|s| s.agents.consent.texts.borrow().as_ref().map(|t| t.title.clone())).expect("asked");
    let state = ui.fx.state.clone();
    ui.cx.update(|_, cx| with_host(&state, cx, |_, _| {}));
    assert_eq!(notified(), std::slice::from_ref(&title));
    ui.click("consent-deny");

    ui.cx.deactivate_window();
    for _ in 0..2 {
        ui.cx.update(|_, cx| with_host(&state, cx, |h, _| h.set_prompt(Some(MeetingApp::Zoom))));
        ui.cx.run_until_parked();
    }
    assert!(active(ui));
    assert_eq!(notified(), [title, prompt_text(MeetingApp::Zoom)]);
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn tray_quit_during_an_export_asks_first(cx: &mut TestAppContext) {
    let (mut ui, _counts, _out) = rec_ui(cx, "tray-quit-export", Settings::default());
    ui.set(|s, _| s.ed.export.view.exporting = true);
    let state = ui.fx.state.clone();
    ui.cx.update(|window, cx| {
        let handle = window.window_handle();
        state.update(cx, |s, _| s.window = handle.downcast());
        crate::tray::apply(&state, recorder::platform::linux::tray::TrayAction::Quit, cx)
    });
    ui.cx.run_until_parked();
    assert!(ui.cx.has_pending_prompt(), "quit must ask while an export runs");
    ui.cx.simulate_prompt_answer("Keep exporting");
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn tray_quit_with_the_window_closed_opens_one_to_ask(cx: &mut TestAppContext) {
    let (mut ui, _counts, _out) = rec_ui(cx, "tray-quit-hidden", Settings::default());
    ui.set(|s, _| (s.ed.export.view.exporting, s.window) = (true, None));
    let state = ui.fx.state.clone();
    ui.cx.update(|_, cx| crate::tray::apply(&state, recorder::platform::linux::tray::TrayAction::Quit, cx));
    ui.cx.run_until_parked();
    assert!(ui.cx.has_pending_prompt(), "quit must ask while an export runs");
    assert!(ui.get(|s| s.window.is_some() && !s.quit_asked));
}

/// What a phone or agent start needs: a fake strip, this system having one or not, and the notifications counted.
fn unattended<'a>(cx: &'a mut TestAppContext, tag: &str, strip: bool) -> (Ui<'a>, Counts, TempDir) {
    let (mut ui, counts, out) = rec_ui(cx, tag, Settings { after_record: AfterRecord::Nothing, ..Settings::default() });
    ui.cx.update(|_, _| indicator::fake::install());
    NOTIFIED.with(|n| n.borrow_mut().clear());
    ui.set(|s, _| {
        s.reasons = recorder::app::caps::Reasons::new(if strip { |_| Support::Yes } else { no });
        s.sys.notify = |title, _| NOTIFIED.with(|n| n.borrow_mut().push(title.into()));
    });
    (ui, counts, out)
}

fn start_as(ui: &mut Ui, origin: Origin) -> Result<(), String> {
    let state = ui.fx.state.clone();
    ui.cx.update(|_, cx| {
        with_host(&state, cx, |h, c| {
            c.set_strip_name("Pixel".into());
            start_from(h, c, origin, None, None, None)
        })
    })
}

#[gpui::test]
fn a_phone_start_is_on_the_strip_and_notified_until_stopped(cx: &mut TestAppContext) {
    let (mut ui, counts, _out) = unattended(cx, "remote-strip", true);
    start_as(&mut ui, Origin::Remote).expect("start");
    assert_eq!(indicator::fake::log(), ["open remote Pixel"]);
    assert_eq!(NOTIFIED.with(|n| n.borrow().clone()), ["Recording, started from Pixel"]);
    pump(&mut ui, "started", |s| settled(s) && s.recording);
    assert!(indicator::is_shown());
    indicator::fake::press_stop();
    pump(&mut ui, "strip stop", |s| settled(s) && !s.recording);
    assert_eq!(counts.stops(), 1);
    assert!(!indicator::is_shown());
}

#[gpui::test]
fn without_a_strip_a_phone_is_refused_and_on_linux_an_agent_too(cx: &mut TestAppContext) {
    let (mut ui, counts, _out) = unattended(cx, "no-strip", false);
    assert!(start_as(&mut ui, Origin::Remote).is_err());
    assert_eq!(counts.starts(), 0);
    assert!(NOTIFIED.with(|n| n.borrow().is_empty()));
    // Linux: an agent's recording must not be invisible either, the strip or nothing
    if cfg!(target_os = "linux") {
        indicator::fake::fail_to_open(true);
        assert!(start_as(&mut ui, Origin::Agent).is_err());
        assert_eq!(counts.starts(), 0);
        assert!(NOTIFIED.with(|n| n.borrow().is_empty()));
        return;
    }
    start_as(&mut ui, Origin::Agent).expect("start");
    pump(&mut ui, "started", |s| settled(s) && s.recording);
    assert!(indicator::fake::log().is_empty());
    assert_eq!(NOTIFIED.with(|n| n.borrow().clone()), ["Recording, started by an agent"]);
}

#[cfg(target_os = "linux")]
thread_local!(static TOKEN_DIR: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) });

#[cfg(target_os = "linux")]
#[gpui::test]
fn choosing_a_window_on_the_portal_only_forgets_that_token(cx: &mut TestAppContext) {
    use recorder::platform::linux::{portal::SourceKind, token_store};
    let (mut ui, _counts, out) = rec_ui(cx, "portal-window", Settings::default());
    let dir = out.0.join("state");
    token_store::save(&dir, SourceKind::Monitor, "mon").unwrap();
    token_store::save(&dir, SourceKind::Window, "win").unwrap();
    TOKEN_DIR.with(|d| *d.borrow_mut() = Some(dir.clone()));
    ui.set(|s, _| {
        s.sys.portal_window = || true;
        s.sys.state_dir = || TOKEN_DIR.with(|d| d.borrow().clone());
        s.recording = true;
        s.open_picker();
    });
    assert_eq!(token_store::load(&dir, SourceKind::Window).as_deref(), Some("win"), "nothing is forgotten while recording");
    ui.set(|s, _| {
        s.recording = false;
        s.open_picker();
    });
    assert_eq!(token_store::load(&dir, SourceKind::Window), None);
    assert_eq!(token_store::load(&dir, SourceKind::Monitor).as_deref(), Some("mon"));
    assert!(ui.get(|s| !s.devices.windows.open));
    ui.set(|s, _| assert!(s.devices.windows.begin_load(), "no window list was asked for"));
}
