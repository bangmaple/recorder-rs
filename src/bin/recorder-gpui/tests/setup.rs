//! First-run setup: when it is shown, its three steps, and that nothing is written until it ends.

use gpui::{px, size, AppContext, TestAppContext};
use recorder::settings::{LanguagePref, MicChoice, Settings};

use super::{app_names, english_os, lang_lock, mic::previews, temp_settings, test_ctx, yes, Ui};
use crate::state::AppState;

fn first_run<'a>(cx: &'a mut TestAppContext, tag: &str) -> Ui<'a> {
    let ui = Ui::saved_as(cx, tag, None);
    ui.cx.simulate_resize(size(px(360.), px(440.)));
    ui.cx.run_until_parked();
    ui
}

fn drawn(ui: &mut Ui, selector: &'static str) -> bool {
    ui.cx.debug_bounds(selector).is_some()
}

fn step(ui: &mut Ui) -> Option<u8> {
    ui.get(|s| s.setup)
}

#[gpui::test]
fn shown_only_without_a_settings_file(cx: &mut TestAppContext) {
    {
        let _lang = lang_lock();
        app_names();
        cx.update(gpui_component::init);
        let path = temp_settings("setup-corrupt");
        std::fs::write(&path, "{not json").expect("settings");
        let state = cx.new(|cx| AppState::new(path, Some((1920, 1080)), yes, english_os, test_ctx(), cx));
        assert_eq!(state.read_with(cx, |s, _| s.setup), None, "a damaged file is not a first run");
    }
    {
        // a `Ui` holds the language lock: it must go before the next one is built
        let mut ui = first_run(cx, "setup-shown");
        assert_eq!(step(&mut ui), Some(0));
        assert!(drawn(&mut ui, "setup"));
    }
    let mut ui = Ui::saved_as(cx, "setup-not-shown", Some(Settings::default()));
    assert_eq!(step(&mut ui), None);
    assert!(!drawn(&mut ui, "setup"));
}

#[gpui::test]
fn three_steps_with_back_next_skip(cx: &mut TestAppContext) {
    let mut ui = first_run(cx, "setup-steps");
    ui.cx.simulate_resize(size(px(320.), px(400.)));
    ui.cx.run_until_parked();
    for (n, here) in ["setup-language", "mic-select", "setup-dir"].into_iter().enumerate() {
        assert_eq!(step(&mut ui), Some(n as u8));
        assert!(drawn(&mut ui, here), "{here}");
        assert_eq!(drawn(&mut ui, "setup-back"), n > 0);
        for button in ["setup-skip", "setup-next"] {
            let b = ui.at(button);
            assert!(b.bottom() <= px(400.) && b.right() <= px(320.), "{button} {b:?}");
        }
        if n < 2 {
            ui.click("setup-next");
        }
    }
    ui.click("setup-back");
    assert_eq!(step(&mut ui), Some(1));
    ui.click("setup-next");
    ui.press("enter"); // Next keeps the focus: on the last step it finishes
    assert_eq!(step(&mut ui), None);
    assert!(!drawn(&mut ui, "setup"));
}

#[gpui::test]
fn nothing_is_saved_until_finish_or_skip(cx: &mut TestAppContext) {
    let mut ui = first_run(cx, "setup-unsaved");
    ui.click("setup-language");
    ui.cx.simulate_keystrokes("down down down enter");
    ui.cx.run_until_parked();
    assert_eq!(ui.get(|s| s.controls.language_index), 3, "the pick applies");
    ui.click("setup-next");
    ui.click("mic-select");
    ui.cx.simulate_keystrokes("down enter");
    ui.cx.run_until_parked();
    assert!(ui.get(|s| s.store.stash.mic.is_some()));
    // what a recording start, a hotkey or an update check save through, and a quit
    assert_eq!(ui.set(|s, _| s.persist()), Ok(false));
    ui.set(|s, _| s.save_at_exit());
    assert!(!ui.fx.path.exists());
    ui.click("setup-next");
    ui.click("setup-next");
    let saved = ui.saved();
    assert_eq!(saved.language, LanguagePref::Fr);
    assert_eq!(saved.mic, Some(MicChoice { id: "a".into(), name: "Desk mic".into() }));
}

#[gpui::test]
fn finish_writes_even_all_defaults(cx: &mut TestAppContext) {
    let mut ui = first_run(cx, "setup-defaults");
    for _ in 0..3 {
        ui.click("setup-next");
    }
    assert!(ui.fx.path.exists());
    assert!(ui.saved().advanced_hint_seen);
    assert!(!drawn(&mut ui, "simple-advanced-line"));
}

#[gpui::test]
fn skip_on_step_one_saves(cx: &mut TestAppContext) {
    let mut ui = first_run(cx, "setup-skip");
    ui.click("setup-skip");
    assert_eq!(step(&mut ui), None);
    assert!(ui.fx.path.exists() && ui.saved().advanced_hint_seen);
}

#[gpui::test]
fn a_preview_error_still_allows_next(cx: &mut TestAppContext) {
    super::mic::fail_previews("no sound server");
    let mut ui = first_run(cx, "setup-error");
    ui.click("setup-next");
    ui.cx.executor().advance_clock(std::time::Duration::from_millis(150));
    ui.cx.run_until_parked();
    assert!(drawn(&mut ui, "mic-notice"));
    ui.click("setup-next");
    assert_eq!(step(&mut ui), Some(2));
}

#[gpui::test]
fn preview_stops_after_step_two(cx: &mut TestAppContext) {
    let mut ui = first_run(cx, "setup-preview");
    assert_eq!(previews(), (0, 0), "nothing listens before the microphone step");
    ui.click("setup-next");
    assert_eq!(previews(), (1, 0));
    ui.click("setup-next");
    assert_eq!(previews(), (1, 1));
    ui.click("setup-back");
    ui.click("setup-skip");
    assert_eq!(previews(), (2, 2));
}
