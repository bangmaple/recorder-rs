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

#[gpui::test]
fn a_build_is_fetched_only_on_a_click_and_a_failure_says_why(cx: &mut TestAppContext) {
    use recorder::platform::ffmpeg_builds::{Build, Part, Store};
    const BUILDS: &[Build] = &[Build {
        id: "fixture",
        name: "Fixture 9.1",
        licence: "GPL v3",
        contents: "test",
        parts: &[Part { url: "https://github.com/o/r/a.tar", size: 2_000_000, sha256: "0" }],
        programs: &[],
    }];
    let mut ui = Ui::new(cx, "about-ffmpeg", Settings::default());
    let base = std::env::temp_dir().join(format!("rs-gpui-ffbuild-{}", std::process::id()));
    ui.set(|s, _| {
        s.ffmpeg.store = Some(Store { base: base.clone(), app: "app", builds: BUILDS });
        s.spawner = |job| {
            job();
            Ok(())
        };
    });
    ui.click("nav-About");
    ui.at("fixture-facts-from github.com \u{b7} 2 MB \u{b7} GPL v3");
    assert!(!base.exists(), "showing the page fetches and writes nothing");
    ui.set(|s, _| s.recording = true);
    ui.click("fixture");
    assert!(ui.get(|s| s.ffmpeg.note.is_none()), "locked while recording");
    ui.set(|s, _| s.recording = false);
    ui.click("fixture");
    let note = ui.get(|s| s.ffmpeg.note.clone()).unwrap();
    assert!(note.starts_with("Not installed") && note.contains("no network in tests"), "{note}");
    ui.at("ffmpeg-note");
    let _ = std::fs::remove_dir_all(base);
}
