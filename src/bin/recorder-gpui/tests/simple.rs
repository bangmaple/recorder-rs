//! Simple and Advanced: which layout the shell draws, the window's size, and what each switch writes.

use std::time::Duration;

use gpui::{px, size, TestAppContext, WindowBounds};
use recorder::platform::caps::{Capability, Support};
use recorder::meeting::MeetingApp;
use recorder::app::settings::{pick, AUDIOS, RECORD_MODES};
use recorder::settings::{AudioSource, LanguagePref, RecordMode, Settings, SimpleMode, Toggles, UiMode};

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

#[gpui::test]
fn toggles_are_per_mode_and_copied_to_settings(cx: &mut TestAppContext) {
    let mut ui = simple(cx, "panel-toggles", Some(Settings::default()));
    assert!(drawn(&mut ui, "simple-mic-on") && ui.hover_shows("simple-mic", "hint"));
    ui.click("simple-mic");
    assert_eq!(live(&mut ui).1, AudioSource::System);
    assert!(!ui.saved().simple_toggles[0].mic);
    assert!(drawn(&mut ui, "simple-mic-off") && ui.hover_shows("simple-mic", "hint"));
    ui.click("simple-mode-meeting");
    assert_eq!(ui.saved().simple_mode, SimpleMode::Meeting);
    assert_eq!(live(&mut ui).1, AudioSource::Both, "Meeting keeps its own toggles");
    assert!(drawn(&mut ui, "simple-mic-on"));
    ui.click("simple-webcam");
    assert!(live(&mut ui).2 && ui.saved().simple_toggles[1].webcam && !ui.saved().simple_toggles[0].webcam);
    ui.click("simple-sound");
    assert_eq!(live(&mut ui).1, AudioSource::Mic);
    ui.click("simple-gear");
    assert!(ui.get(|s| s.gear_open));
}

#[gpui::test]
fn audio_hides_webcam_and_target(cx: &mut TestAppContext) {
    let mut ui = simple(cx, "panel-audio", Some(Settings::default()));
    assert!(drawn(&mut ui, "simple-webcam") && drawn(&mut ui, "simple-target"));
    ui.click("simple-mode-audio");
    assert_eq!(live(&mut ui).0, RecordMode::Audio);
    assert!(!drawn(&mut ui, "simple-webcam") && !drawn(&mut ui, "simple-target"));
}

fn fullscreen_only(_: Capability) -> Support {
    Support::No("not on this system")
}

#[gpui::test]
fn target_chip_lists_only_supported(cx: &mut TestAppContext) {
    let mut ui = simple(cx, "panel-target", Some(Settings::default()));
    // mic, sound, webcam, gear, then the chip: the keyboard opens it too
    for _ in 0..5 {
        ui.cx.simulate_keystrokes("tab");
    }
    ui.press("enter");
    assert!(drawn(&mut ui, "simple-target-Window"), "Enter opens the menu");
    ui.press("escape");
    assert!(!drawn(&mut ui, "simple-target-Window"));
    ui.click("simple-target");
    assert!(drawn(&mut ui, "simple-target-Fullscreen") && drawn(&mut ui, "simple-target-Area"));
    ui.click("simple-target-Window");
    assert_eq!(ui.saved().simple_target, RecordMode::Window);
    assert_eq!(live(&mut ui).0, RecordMode::Window);
    ui.set(|s, _| (s.devices.windows.open, s.support) = (false, fullscreen_only));
    ui.click("simple-target");
    assert!(!drawn(&mut ui, "simple-target-Fullscreen"), "one entry is a plain label");
}

#[gpui::test]
fn rec_is_disabled_with_a_reason_when_audio_has_no_source(cx: &mut TestAppContext) {
    let off = Toggles { mic: false, sound: false, webcam: false };
    let silent = Settings { simple_toggles: [off.clone(), off.clone(), off], ..Settings::default() };
    let mut ui = simple(cx, "panel-silent", Some(silent));
    assert!(!drawn(&mut ui, "simple-refusal"), "Test records silent video");
    ui.click("simple-mode-audio");
    assert!(drawn(&mut ui, "simple-refusal"));
    let before = ui.get(|s| s.status.clone());
    ui.click("simple-rec");
    assert!(ui.get(|s| !s.busy && !s.recording && s.status == before));
}

#[gpui::test]
fn status_line_shows_free_space_then_time_and_size(cx: &mut TestAppContext) {
    let out = super::temp_settings("panel-out").parent().unwrap().to_path_buf();
    let mut ui = simple(cx, "panel-status", Some(Settings { output_dir: out, ..Settings::default() }));
    assert!(ui.get(|s| s.simple_free.is_some_and(|b| b > 0)));
    assert!(drawn(&mut ui, "simple-status-free") && drawn(&mut ui, "simple-last"));
    assert!(!drawn(&mut ui, "simple-pause") && !drawn(&mut ui, "simple-status-time"));
    ui.set(|s, _| (s.recording, s.elapsed, s.file_size) = (true, "00:01:05".into(), "3.2".into()));
    assert!(drawn(&mut ui, "simple-status-time") && !drawn(&mut ui, "simple-status-free"));
    assert!(drawn(&mut ui, "simple-pause") && !drawn(&mut ui, "simple-last"));
    ui.set(|s, _| s.simple_free = None);
    ui.cx.executor().advance_clock(Duration::from_secs(31));
    ui.cx.run_until_parked();
    assert_eq!(ui.get(|s| s.simple_free), None, "no disk reads while recording");
    ui.set(|s, _| s.recording = false);
    assert!(ui.get(|s| s.simple_free.is_some()), "read again after the stop");
    ui.set(|s, _| s.simple_free = None);
    ui.cx.executor().advance_clock(Duration::from_secs(31));
    ui.cx.run_until_parked();
    assert!(ui.get(|s| s.simple_free.is_some()), "read every 30 s");
}

#[gpui::test]
fn custom_chip_appears_with_overlays_on(cx: &mut TestAppContext) {
    let mut ui = simple(cx, "panel-custom", Some(Settings::default()));
    assert!(!drawn(&mut ui, "simple-custom"));
    ui.set(|s, cx| s.edit(cx, |c| c.clicks = true));
    assert!(drawn(&mut ui, "simple-custom"));
}

#[gpui::test]
fn mode_words_move_with_arrow_keys_and_tab_reaches_everything(cx: &mut TestAppContext) {
    // "last" is a stop only when the save folder holds a recording: give it its own, not the user's Videos folder
    let out = std::env::temp_dir().join(format!("rrs-panel-keys-{}", std::process::id()));
    std::fs::create_dir_all(&out).unwrap();
    std::fs::write(out.join("last.mp4"), b"x").unwrap();
    let mut ui = simple(cx, "panel-keys", Some(Settings { output_dir: out.clone(), advanced_hint_seen: true, ..Settings::default() }));
    ui.click("simple-mode-test");
    ui.press("right");
    assert_eq!(ui.saved().simple_mode, SimpleMode::Meeting);
    ui.press("left left");
    assert_eq!(ui.saved().simple_mode, SimpleMode::Audio, "arrows wrap");
    ui.press("right");
    // mic, sound, webcam, gear, target, mode words, last, REC, screenshot
    let mut seen = Vec::new();
    for _ in 0..20 {
        ui.cx.simulate_keystrokes("tab");
        ui.cx.run_until_parked();
        let at = ui.cx.update(|window, cx| window.focused(cx));
        if at.is_some() && !seen.contains(&at) {
            seen.push(at);
        }
    }
    assert_eq!(seen.len(), 9);
    let _ = std::fs::remove_dir_all(&out);
}

#[gpui::test]
fn fits_at_320_by_400_with_long_strings(cx: &mut TestAppContext) {
    let saved = Settings { language: LanguagePref::Fr, clicks: true, ..Settings::default() };
    let mut ui = simple(cx, "panel-small", Some(saved));
    ui.set(|s, _| s.status = "A very long failure message about a folder name. ".repeat(20).into());
    resize(&mut ui, 320., 400.);
    for selector in ["simple-rec", "simple-shot", "simple-mode-audio", "simple-hint", "simple-note", "simple-advanced-line"] {
        let b = ui.at(selector);
        assert!(b.left() >= px(0.) && b.right() <= px(320.) && b.bottom() <= px(400.), "{selector} {b:?}");
    }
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

#[gpui::test]
fn mode_words_stay_put_however_the_description_wraps(cx: &mut TestAppContext) {
    let mut ui = simple(cx, "panel-tabs", Some(Settings { advanced_hint_seen: true, ..Settings::default() }));
    let top = |ui: &mut Ui, width: f32| {
        resize(ui, width, 440.);
        ui.at("simple-modes").top()
    };
    // one line in a wide window, two in the normal one
    assert_eq!(top(&mut ui, 900.), top(&mut ui, 360.));
}

#[gpui::test]
fn the_summary_is_redrawn_when_the_trial_encodes_find_no_hardware_encoder(cx: &mut TestAppContext) {
    let mut ui = simple(cx, "summary-cpu", Some(Settings::default()));
    assert!(ui.get(|s| s.summary.ends_with("HEVC")), "{}", ui.get(|s| s.summary.clone()));
    ui.set(|s, _| s.set_codec_caps(recorder::engine::ffmpeg::CodecCaps { software_only: true, ..Default::default() }));
    assert!(ui.get(|s| s.summary.ends_with("H.264")), "{}", ui.get(|s| s.summary.clone()));
}

#[gpui::test]
fn the_summary_follows_a_resolution_change_when_the_window_is_used_again(cx: &mut TestAppContext) {
    let mut ui = simple(cx, "display-change", Some(Settings::default()));
    ui.set(|s, _| s.sys.display = || Some((1735, 949)));
    ui.cx.deactivate_window();
    ui.cx.update(|window, _| window.activate_window());
    ui.cx.run_until_parked();
    assert!(ui.get(|s| s.summary.contains("1735×949")), "{}", ui.get(|s| s.summary.clone()));
}

#[gpui::test]
fn a_failure_message_goes_away_with_the_mode_that_raised_it(cx: &mut TestAppContext) {
    let mut ui = simple(cx, "simple-mode-status", Some(Settings::default()));
    ui.set(|s, _| s.status = "No screen capture backend on this system".into());
    ui.cx.run_until_parked();
    // the mode that is already on changes nothing
    ui.click("simple-mode-test");
    assert!(drawn(&mut ui, "simple-note"));
    ui.click("simple-mode-audio");
    assert!(!drawn(&mut ui, "simple-note"), "{}", ui.get(|s| s.status.clone()));
}

#[gpui::test]
fn a_long_message_wraps_instead_of_being_cut(cx: &mut TestAppContext) {
    let mut ui = simple(cx, "simple-long-note", Some(Settings { advanced_hint_seen: true, ..Settings::default() }));
    let height = |ui: &mut Ui, text: &str| {
        let text = text.to_string();
        ui.set(move |s, _| s.status = text.into());
        ui.cx.run_until_parked();
        ui.at("simple-note").size.height
    };
    let one = height(&mut ui, "Saved");
    let long = height(&mut ui, &"Saved the recording to a folder with a long name. ".repeat(3));
    assert!(long >= one * 2., "{long:?} vs {one:?}");
}

/// macOS only fills `access`; the other systems leave it empty and draw nothing.
#[gpui::test]
fn permission_buttons_show_in_both_layouts_only_while_access_is_missing(cx: &mut TestAppContext) {
    use recorder::platform::macos::pure::{Ask, Grants};
    static ASKED: std::sync::Mutex<Vec<Ask>> = std::sync::Mutex::new(Vec::new());
    let mut ui = simple(cx, "simple-access", Some(Settings::default()));
    assert!(!drawn(&mut ui, "access"), "not a Mac: nothing");
    let none = Grants { screen: false, screen_at_start: false, screen_asked: false, mic: 0 };
    ui.set(|s, cx| {
        s.access = Some(none);
        s.asker = |a| ASKED.lock().unwrap().push(a);
        cx.notify();
    });
    assert!(drawn(&mut ui, "access-screen") && drawn(&mut ui, "access-mic") && !drawn(&mut ui, "access-note"));
    assert!(drawn(&mut ui, "simple-rec") && f32::from(ui.at("simple-rec").bottom()) <= 440., "the record button stays on screen");
    ui.click("access-screen");
    assert!(drawn(&mut ui, "access-note"), "the restart is announced");
    ui.click("access-screen");
    ui.click("access-mic");
    assert_eq!(*ASKED.lock().unwrap(), [Ask::ScreenPrompt, Ask::ScreenSettings, Ask::MicPrompt]);
    switch(&mut ui, |s, w, cx| s.set_ui_mode(UiMode::Advanced, w, cx));
    assert!(drawn(&mut ui, "access-screen") && drawn(&mut ui, "access-mic") && drawn(&mut ui, "nav-Home"));
    ui.set(|s, cx| {
        s.access = Some(Grants { screen: true, screen_at_start: true, screen_asked: true, mic: 3 });
        cx.notify();
    });
    assert!(!drawn(&mut ui, "access"), "everything allowed: gone");
}
