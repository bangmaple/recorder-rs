//! The Audio and About pages.

use gpui::TestAppContext;
use recorder::settings::Settings;

use super::Ui;

#[gpui::test]
fn audio_select_matches_toolbar_toggles(cx: &mut TestAppContext) {
    let mut ui = Ui::new(cx, "audio", Settings::default());
    ui.click("nav-Audio");
    ui.set(|s, cx| s.edit(cx, |c| c.audio_index = 0));
    let pick = |ui: &mut Ui, downs: usize| {
        ui.click("source");
        for _ in 0..downs {
            ui.cx.simulate_keystrokes("down");
        }
        ui.cx.simulate_keystrokes("enter");
        ui.cx.run_until_parked();
        ui.get(|s| s.controls.audio_index)
    };
    assert_eq!(pick(&mut ui, 3), 3);
    ui.click("speaker");
    assert_eq!(ui.get(|s| s.controls.audio_index), 2);
    ui.click("mic");
    assert_eq!(pick(&mut ui, 1), 1, "the select follows the toolbar");
    ui.click("mic");
    assert_eq!(pick(&mut ui, 1), 0, "down from Both wraps to None");
}

#[gpui::test]
fn audio_select_is_locked_while_recording_or_busy(cx: &mut TestAppContext) {
    let mut ui = Ui::new(cx, "audio-locked", Settings::default());
    ui.click("nav-Audio");
    for (recording, busy) in [(true, false), (false, true)] {
        ui.set(|s, _| (s.recording, s.busy) = (recording, busy));
        let before = ui.get(|s| s.controls.audio_index);
        ui.click("source");
        ui.cx.simulate_keystrokes("down enter");
        ui.cx.run_until_parked();
        assert_eq!(ui.get(|s| s.controls.audio_index), before);
        assert!(ui.hover_shows("source", "hint"));
    }
}

#[gpui::test]
fn about_shows_checking_then_the_ffmpeg_version(cx: &mut TestAppContext) {
    let mut ui = Ui::new(cx, "about", Settings::default());
    ui.click("nav-About");
    ui.set(|s, _| s.ffmpeg_version = None);
    ui.at("ffmpeg-Checking…");
    ui.set(|s, _| s.ffmpeg_version = Some("8.0".into()));
    ui.at("ffmpeg-8.0");
}
