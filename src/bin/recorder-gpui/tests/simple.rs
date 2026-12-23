//! Simple and Advanced: which layout the shell draws, the window's size, and what each switch writes.

use gpui::{px, size, TestAppContext, WindowBounds};
use recorder::meeting::MeetingApp;
use recorder::app::settings::{pick, AUDIOS, RECORD_MODES};
use recorder::settings::{AudioSource, RecordMode, Settings, SimpleMode, Toggles, UiMode};

use super::Ui;
use crate::{
    shell,
    state::{AppState, Page},
};

/// The Simple panel as `open` sizes it.
fn simple<'a>(cx: &'a mut TestAppContext, tag: &str, settings: Option<Settings>) -> Ui<'a> {
    let mut ui = Ui::saved_as(cx, tag, settings);
    resize(&mut ui, 360., 440.);
    ui
}

fn resize(ui: &mut Ui, w: f32, h: f32) {
    ui.cx.simulate_resize(size(px(w), px(h)));
    ui.cx.run_until_parked();
}

fn switch(ui: &mut Ui, f: impl FnOnce(&mut AppState, &mut gpui::Window, &mut gpui::Context<AppState>)) {
    let state = ui.fx.state.clone();
    ui.cx.update(|window, cx| state.update(cx, |s, cx| f(s, window, cx)));
    ui.cx.run_until_parked();
}

/// The test platform resizes the window without telling gpui; this tells it.
fn window_size(ui: &mut Ui) -> (f32, f32) {
    let s = ui.cx.update(|window, _| window.bounds().size);
    ui.cx.simulate_resize(s);
    ui.cx.run_until_parked();
    (f32::from(s.width), f32::from(s.height))
}

fn drawn(ui: &mut Ui, selector: &'static str) -> bool {
    ui.cx.debug_bounds(selector).is_some()
}

/// What the live settings record, as (mode, audio, webcam).
fn live(ui: &mut Ui) -> (RecordMode, AudioSource, bool) {
    ui.get(|s| (pick(&RECORD_MODES, s.controls.record_mode), pick(&AUDIOS, s.controls.audio_index), s.controls.webcam))
}

fn meeting_mic_only() -> Settings {
    let off = Toggles { mic: true, sound: false, webcam: true };
    Settings {
        simple_mode: SimpleMode::Meeting,
        simple_toggles: [Toggles::default(), off, Toggles::default()],
        ..Settings::default()
    }
}

#[gpui::test]
fn opens_simple_at_360_by_440_without_a_sidebar(cx: &mut TestAppContext) {
    let mut ui = simple(cx, "simple-open", None);
    assert!(ui.get(|s| s.first_run && s.simple_shown()));
    let options = ui.cx.update(|_, cx| (shell::options(true, cx), shell::options(false, cx)));
    let sized = |o: &gpui::WindowOptions| match o.window_bounds {
        Some(WindowBounds::Windowed(b)) => b.size,
        _ => panic!("not a plain window"),
    };
    assert_eq!(sized(&options.0), size(px(360.), px(440.)));
    assert_eq!(sized(&options.1), size(px(720.), px(520.)));
    assert_eq!(options.0.window_min_size, Some(size(px(320.), px(400.))));
    assert!(drawn(&mut ui, "simple-panel"));
    assert!(!drawn(&mut ui, "nav-Home") && !drawn(&mut ui, "rec") && !drawn(&mut ui, "status-row"));
    assert!(!ui.fx.path.exists(), "a first run writes nothing by itself");
}

#[gpui::test]
fn switching_resizes_and_is_remembered(cx: &mut TestAppContext) {
    let mut ui = simple(cx, "simple-switch", Some(Settings::default()));
    switch(&mut ui, |s, w, cx| s.set_ui_mode(UiMode::Advanced, w, cx));
    assert_eq!(window_size(&mut ui), (720., 520.));
    assert_eq!(ui.saved().ui_mode, UiMode::Advanced);
    assert!(drawn(&mut ui, "nav-Home") && !drawn(&mut ui, "simple-panel") && !drawn(&mut ui, "back-to-simple"));
    ui.click("nav-simple");
    assert_eq!(window_size(&mut ui), (360., 440.));
    assert_eq!(ui.saved().ui_mode, UiMode::Simple);
    assert!(drawn(&mut ui, "simple-panel") && !drawn(&mut ui, "nav-simple"));
}

#[gpui::test]
fn startup_and_return_reapply_the_mode_and_target(cx: &mut TestAppContext) {
    let saved = Settings { simple_target: RecordMode::Window, audio: AudioSource::None, ..meeting_mic_only() };
    let mut ui = simple(cx, "simple-reapply", Some(saved));
    assert_eq!(live(&mut ui), (RecordMode::Window, AudioSource::Mic, true));
    assert_eq!(ui.saved().audio, AudioSource::None, "starting does not write");
    switch(&mut ui, |s, w, cx| s.set_ui_mode(UiMode::Advanced, w, cx));
    ui.set(|s, cx| s.edit(cx, |c| (c.record_mode, c.audio_index, c.webcam) = (1, 0, false)));
    assert_ne!(live(&mut ui), (RecordMode::Window, AudioSource::Mic, true));
    switch(&mut ui, |s, w, cx| s.set_ui_mode(UiMode::Simple, w, cx));
    assert_eq!(live(&mut ui), (RecordMode::Window, AudioSource::Mic, true));
    assert_eq!(ui.saved().audio, AudioSource::Mic);
}

#[gpui::test]
fn peek_keeps_the_saved_mode(cx: &mut TestAppContext) {
    let mut ui = simple(cx, "simple-peek", Some(meeting_mic_only()));
    switch(&mut ui, |s, w, cx| s.peek_advanced(Page::Audio, w, cx));
    assert_eq!(window_size(&mut ui), (720., 520.));
    assert!(ui.get(|s| s.showing(Page::Audio) && !s.simple_shown()));
    ui.set(|s, cx| s.edit(cx, |c| c.audio_index = 0));
    assert_eq!(ui.saved().ui_mode, UiMode::Simple);
    assert!(drawn(&mut ui, "back-to-simple") && !drawn(&mut ui, "nav-simple"));
    ui.click("back-to-simple");
    assert_eq!(window_size(&mut ui), (360., 440.));
    assert!(drawn(&mut ui, "simple-panel"));
    assert!(ui.get(|s| !s.showing(Page::Audio)), "a page behind the panel is not live");
    assert_eq!(live(&mut ui).1, AudioSource::Mic, "the Simple mode is applied again");
}

#[gpui::test]
fn switching_while_recording_changes_no_recording_setting(cx: &mut TestAppContext) {
    let saved = Settings { ui_mode: UiMode::Advanced, simple_target: RecordMode::Window, ..meeting_mic_only() };
    let mut ui = Ui::saved_as(cx, "simple-locked", Some(saved));
    let before = (live(&mut ui), ui.saved());
    ui.set(|s, _| s.recording = true);
    switch(&mut ui, |s, w, cx| s.set_ui_mode(UiMode::Simple, w, cx));
    ui.set(|s, cx| s.apply_simple(cx));
    assert_eq!(live(&mut ui), before.0);
    assert_eq!(ui.saved(), Settings { ui_mode: UiMode::Simple, ..before.1 });
}

#[gpui::test]
fn consent_prompt_banner_notice_and_window_picker_show_in_simple(cx: &mut TestAppContext) {
    let mut a = super::agents::agent(cx, "simple-consent", false);
    switch(&mut a.ui, |s, w, cx| s.set_ui_mode(UiMode::Simple, w, cx));
    resize(&mut a.ui, 360., 440.);
    let _reply = a.ask(super::agents::start());
    assert!(drawn(&mut a.ui, "consent-dialog"));
    let ui = &mut a.ui;
    ui.click("consent-deny");
    ui.set(|s, _| s.meetings.warning = Some("capture".into()));
    assert!(drawn(ui, "capture-banner") && drawn(ui, "simple-panel"));
    ui.set(|s, _| s.meetings.prompt = Some(MeetingApp::Zoom));
    let prompt = ui.at("meeting-prompt");
    assert!(prompt.left() >= px(0.) && prompt.right() <= px(360.), "{prompt:?}");
    ui.set(|s, _| (s.meetings.prompt, s.meeting_notice_open) = (None, true));
    assert!(drawn(ui, "meeting-notice"));
    ui.set(|s, _| (s.meeting_notice_open, s.devices.windows.open) = (false, true));
    assert!(drawn(ui, "window-picker"));
}

#[gpui::test]
fn existing_user_sees_the_line_once(cx: &mut TestAppContext) {
    let mut ui = simple(cx, "simple-line", Some(Settings::default()));
    // `Settings::default()` still writes a file: this is not a first run
    assert!(ui.get(|s| !s.first_run));
    assert!(drawn(&mut ui, "simple-advanced-line"));
    ui.click("simple-advanced-dismiss");
    assert!(!drawn(&mut ui, "simple-advanced-line"));
    assert!(ui.saved().advanced_hint_seen);
}

#[gpui::test]
fn a_new_user_does_not_see_the_line(cx: &mut TestAppContext) {
    let mut ui = simple(cx, "simple-new", None);
    assert!(!drawn(&mut ui, "simple-advanced-line"));
}

/// The panel with the gear sheet open.
fn gear<'a>(cx: &'a mut TestAppContext, tag: &str, settings: Settings) -> Ui<'a> {
    let mut ui = simple(cx, tag, Some(settings));
    ui.click("simple-gear");
    ui
}

#[gpui::test]
fn gear_holds_language_folder_updates_about_and_advanced(cx: &mut TestAppContext) {
    let mut ui = gear(cx, "gear-holds", Settings::default());
    for selector in ["gear-dialog", "gear-language", "gear-folder", "gear-browse", "update-card", "page-bottom", "gear-close"] {
        assert!(drawn(&mut ui, selector), "{selector}");
    }
    ui.click("gear-advanced");
    assert_eq!(window_size(&mut ui), (720., 520.));
    assert_eq!(ui.saved().ui_mode, UiMode::Advanced);
    assert!(!drawn(&mut ui, "gear-dialog") && drawn(&mut ui, "nav-Home"));
    ui.click("nav-simple");
    assert!(!drawn(&mut ui, "gear-dialog"), "the sheet stays closed");
}

#[gpui::test]
fn gear_escape_closes_and_focus_returns_to_the_gear(cx: &mut TestAppContext) {
    let mut ui = gear(cx, "gear-escape", Settings::default());
    ui.press("escape");
    assert!(!drawn(&mut ui, "gear-dialog"));
    ui.press("enter");
    assert!(drawn(&mut ui, "gear-dialog"), "the gear has the focus again");
    // Tab stays in the sheet
    for _ in 0..12 {
        ui.keys("tab");
    }
    ui.press("escape");
    assert!(!drawn(&mut ui, "gear-dialog"));
    ui.press("enter");
    ui.click("gear-close");
    assert!(!drawn(&mut ui, "gear-dialog"));
    ui.press("enter");
    assert!(drawn(&mut ui, "gear-dialog"));
}

#[gpui::test]
fn gear_folder_and_language_save(cx: &mut TestAppContext) {
    let mut ui = gear(cx, "gear-save", Settings::default());
    ui.set(|s, _| {
        s.opener = |_| Some("/picked".into());
        s.spawner = |job| {
            job();
            Ok(())
        };
    });
    ui.set(|s, _| s.recording = true);
    ui.click("gear-browse");
    ui.pick_next("gear-language");
    assert_eq!((ui.saved().output_dir, ui.saved().language), (Settings::default().output_dir, Settings::default().language), "locked");
    ui.set(|s, _| s.recording = false);
    ui.click("gear-browse");
    ui.cx.executor().advance_clock(std::time::Duration::from_millis(100));
    ui.cx.run_until_parked();
    assert_eq!(ui.saved().output_dir, std::path::PathBuf::from("/picked"));
    ui.pick_next("gear-language");
    assert_ne!(ui.saved().language, Settings::default().language);
    assert!(drawn(&mut ui, "gear-dialog"));
}

#[gpui::test]
fn gear_scrolls_at_320_by_400(cx: &mut TestAppContext) {
    let mut ui = gear(cx, "gear-small", Settings::default());
    resize(&mut ui, 320., 400.);
    for selector in ["gear-dialog", "gear-advanced", "gear-close", "gear-language", "gear-browse"] {
        let b = ui.at(selector);
        assert!(b.left() >= px(0.) && b.right() <= px(320.) && b.bottom() <= px(400.), "{selector} {b:?}");
    }
    let end = ui.at("page-bottom").bottom();
    assert!(end > px(400.), "nothing to scroll: {end:?}");
    let position = ui.at("gear-language").center();
    ui.cx.simulate_event(gpui::ScrollEvent {
        position,
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-2000.))),
        ..Default::default()
    });
    ui.cx.run_until_parked();
    assert!(ui.at("page-bottom").bottom() < ui.at("gear-close").top());
}

#[gpui::test]
fn gear_is_badged_by_an_available_update(cx: &mut TestAppContext) {
    let mut ui = simple(cx, "gear-badge", Some(Settings::default()));
    assert!(drawn(&mut ui, "simple-gear") && !drawn(&mut ui, "simple-gear-badge"));
    ui.set(|s, _| {
        s.update.model = Some(recorder::update::card::CardModel {
            text: String::new(),
            notes: String::new(),
            notes_url: String::new(),
            action: 2,
            button_text: "Download",
            button_enabled: true,
            tooltip: String::new(),
            progress: -1.,
            disabled: false,
            cancel: false,
            later: true,
        })
    });
    assert!(drawn(&mut ui, "simple-gear-badge"));
}
