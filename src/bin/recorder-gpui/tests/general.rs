//! The General page.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use gpui::{px, TestAppContext};
use recorder::app::caps::Reasons;
use recorder::platform::caps::{Capability, Support};
use recorder::settings::{AfterRecord, Settings};

use super::{act, shell_window, yes, Ui};
use crate::state::Page;

fn general<'a>(cx: &'a mut TestAppContext, tag: &str, settings: Settings) -> Ui<'a> {
    let mut ui = Ui::new(cx, tag, settings);
    ui.click("nav-General");
    ui
}

fn with_folder(dir: &str) -> Settings {
    Settings {
        output_dir: dir.into(),
        ..Settings::default()
    }
}

impl Ui<'_> {
    fn folder(&mut self) -> String {
        self.get(|s| s.controls.out_dir.clone())
    }

    fn saved_folder(&self) -> String {
        self.saved().output_dir.display().to_string()
    }

    pub(super) fn keys(&mut self, keys: &str) {
        self.cx.simulate_keystrokes(keys);
        self.cx.run_until_parked();
    }

    fn typed(&mut self, text: &str) {
        self.cx.simulate_input(text);
        self.cx.run_until_parked();
    }

    fn blur(&mut self) {
        self.cx.update(|window, cx| window.blur(cx));
        self.cx.run_until_parked();
    }

    /// A switch is clicked on its track, at the left of its row.
    pub(super) fn flip(&mut self, switch: &'static str) {
        let row = self.at(switch);
        let at = gpui::point(row.left() + px(18.), row.center().y);
        self.cx.simulate_click(at, gpui::Modifiers::default());
        self.cx.run_until_parked();
    }

    /// Opens a dropdown with a click and confirms the row below the selected one.
    pub(super) fn pick_next(&mut self, select: &'static str) {
        self.click(select);
        self.keys("down enter");
    }
}

#[gpui::test]
fn general_input_switch_and_browse(cx: &mut TestAppContext) {
    let mut ui = general(cx, "input", with_folder("/clips"));
    ui.click("dir");
    ui.keys("end");
    ui.typed("xyz12");
    assert_eq!(ui.folder(), "/clipsxyz12");
    assert_eq!(ui.saved_folder(), "/clips", "typing alone saves nothing");
    ui.keys("enter");
    assert_eq!(ui.saved_folder(), "/clipsxyz12");
    ui.typed("q");
    ui.blur();
    assert_eq!(ui.saved_folder(), "/clipsxyz12q", "focus loss commits");
    assert_eq!(ui.get(|s| s.controls.after_record_index), 3, "the default is the guide");
    ui.pick_next("after");
    assert_eq!(ui.saved().after_record, AfterRecord::Editor);
    ui.pick_next("after");
    assert_eq!(ui.saved().after_record, AfterRecord::Play);
    ui.pick_next("after");
    assert_eq!(ui.saved().after_record, AfterRecord::Nothing);
}

static OPENS: AtomicUsize = AtomicUsize::new(0);

#[gpui::test]
fn browse_button_is_enabled_and_locks(cx: &mut TestAppContext) {
    let mut ui = general(cx, "browse", Settings::default());
    ui.set(|s, _| {
        s.opener = |_| {
            OPENS.fetch_add(1, Ordering::SeqCst);
            None
        };
        s.spawner = |job| {
            job();
            Ok(())
        };
    });
    for (recording, busy) in [(true, false), (false, true)] {
        ui.set(|s, _| (s.recording, s.busy) = (recording, busy));
        ui.click("browse");
        assert_eq!(OPENS.load(Ordering::SeqCst), 0, "locked Browse fired");
        assert!(ui.hover_shows("browse", "hint"));
    }
    ui.set(|s, _| (s.recording, s.busy) = (false, false));
    assert!(!ui.hover_shows("browse", "hint"), "idle Browse has no tooltip");
    ui.click("browse");
    assert_eq!(OPENS.load(Ordering::SeqCst), 1);
    assert!(!ui.get(|s| s.dialog_open), "the closed dialog leaves Browse usable");
}

#[gpui::test]
fn browse_result_commits_once(cx: &mut TestAppContext) {
    let mut ui = general(cx, "pick", with_folder("/clips"));
    ui.set(|s, cx| s.apply_pick(None, cx));
    ui.set(|s, cx| s.apply_pick(Some("/clips".into()), cx));
    assert_eq!(ui.folder(), "/clips");
    ui.set(|s, cx| s.apply_pick(Some("/new".into()), cx));
    assert_eq!((ui.folder(), ui.saved_folder()), ("/new".into(), "/new".into()));
    ui.set(|s, cx| {
        s.recording = true;
        s.apply_pick(Some("/late".into()), cx);
    });
    assert_eq!(ui.folder(), "/new", "a pick after the lock is dropped");
}

#[gpui::test]
fn browse_works_again_after_a_dialog_could_not_start(cx: &mut TestAppContext) {
    let mut ui = general(cx, "nospawn", Settings::default());
    ui.set(|s, cx| s.browse(None, |_| None, |_| Err("no threads left".into()), cx));
    assert!(!ui.get(|s| s.dialog_open));
    assert_eq!(
        ui.get(|s| s.status.clone()).as_ref(),
        "Could not open the folder dialog: no threads left"
    );
    ui.set(|s, _| {
        s.opener = |_| Some(PathBuf::from("/picked"));
        s.spawner = |job| {
            job();
            Ok(())
        };
    });
    ui.click("browse");
    assert_eq!(ui.saved_folder(), "/picked");
}

#[gpui::test]
fn output_folder_commit_needs_a_difference_and_no_lock(cx: &mut TestAppContext) {
    let mut ui = general(cx, "diff", with_folder("/clips"));
    let written = |ui: &Ui| std::fs::metadata(&ui.fx.path).and_then(|m| m.modified()).ok();
    let before = written(&ui);
    ui.click("dir");
    ui.keys("end");
    ui.typed("a");
    ui.keys("backspace enter");
    ui.blur();
    assert_eq!(written(&ui), before, "unchanged text was saved");

    ui.click("dir");
    ui.keys("end");
    ui.typed("z");
    ui.set(|s, _| s.recording = true);
    ui.keys("enter");
    ui.blur();
    assert_eq!(ui.saved_folder(), "/clips", "a locked field saved");
    ui.set(|s, _| s.recording = false);
    assert_eq!(
        ui.saved_folder(),
        "/clipsz",
        "the edit typed before the lock is saved when it ends"
    );
}

#[gpui::test]
fn typing_alone_saves_nothing_even_across_a_lock_and_unlock(cx: &mut TestAppContext) {
    let mut ui = general(cx, "alone", with_folder("/clips"));
    ui.click("dir");
    ui.keys("end");
    ui.typed("q");
    ui.set(|s, _| s.recording = true);
    ui.set(|s, _| s.recording = false);
    assert_eq!(
        ui.saved_folder(),
        "/clips",
        "unlock saved while the field is being edited"
    );
    ui.keys("enter");
    assert_eq!(ui.saved_folder(), "/clipsq");
}

/// 120 characters: a long folder that differs from another one only at its end.
fn long_path(tail: &str) -> String {
    let head = "/home/somebody/Videos/";
    format!("{head}{}{tail}", "a".repeat(120 - head.len() - tail.len()))
}

#[gpui::test]
fn long_output_folder_shows_the_full_path_in_the_tooltip(cx: &mut TestAppContext) {
    let path = long_path("/Videos");
    let mut ui = general(cx, "long", with_folder(&path));
    ui.at("dir-elided");
    assert!(ui.hover_shows("dir", "hint"));
    ui.click("dir");
    assert!(
        ui.cx.debug_bounds("dir-elided").is_none(),
        "a click focuses the real field"
    );
    ui.keys("end");
    ui.typed("q");
    assert_eq!(ui.folder(), format!("{path}q"));
}

#[test]
fn long_output_folder_shows_its_start_and_end() {
    let (a, b) = (long_path("/Videos"), long_path("/Zzzzzz"));
    for dark in [false, true] {
        let (mut cx, window, ui) = shell_window();
        let mut shot = |path: &str| {
            act(&mut cx, window, |cx| {
                crate::theme::apply(cx, dark);
                ui.state.update(cx, |s, cx| {
                    s.page = Page::General;
                    s.controls.out_dir = path.into();
                    cx.notify();
                });
            });
            act(&mut cx, window, |cx| cx.refresh_windows());
            cx.capture_screenshot(window).expect("screenshot")
        };
        let (first, second) = (shot(&a), shot(&b));
        let scale = first.width() as f32 / 720.;
        // the field starts after the nav column and the label, and ends before the Browse button
        let field = (px(160. + 24. + 1. + 120. + 16.), px(720. - 12. - 12. - 90. - 8.));
        let differs = |from: f32, to: f32| {
            let (from, to) = ((from * scale) as u32, (to * scale) as u32);
            (from..to).any(|x| (0..first.height()).any(|y| first.get_pixel(x, y) != second.get_pixel(x, y)))
        };
        let (left, right) = (f32::from(field.0), f32::from(field.1));
        assert!(
            differs(right - (right - left) * 0.4, right),
            "dark={dark}: the end of the path is not visible"
        );
        assert!(
            !differs(left, left + (right - left) / 3.),
            "dark={dark}: the start differs"
        );
    }
}

#[gpui::test]
fn transcript_switch_flips_once_per_click_and_locks(cx: &mut TestAppContext) {
    let mut ui = general(cx, "switch", Settings::default());
    let first = ui.get(|s| s.controls.auto_transcript);
    ui.flip("auto-transcript");
    assert_eq!(ui.saved().auto_transcript, !first);
    ui.flip("auto-transcript");
    assert_eq!(ui.saved().auto_transcript, first);
    ui.set(|s, _| s.recording = true);
    ui.flip("auto-transcript");
    assert_eq!(ui.get(|s| s.controls.auto_transcript), first, "locked while recording");
    assert!(ui.hover_shows("auto-transcript", "hint"));
}

#[gpui::test]
fn general_settings_disabled_while_recording_or_busy(cx: &mut TestAppContext) {
    let mut ui = general(cx, "locked", Settings::default());
    for (recording, busy) in [(true, false), (false, true)] {
        ui.set(|s, _| (s.recording, s.busy) = (recording, busy));
        let before = ui.get(|s| s.controls.clone());
        ui.pick_next("after");
        ui.flip("auto-transcript");
        ui.flip("screenshot-copy");
        assert!(ui.get(|s| s.controls == before));
    }
    // the language still applies while recording
    ui.pick_next("language");
    assert_eq!(ui.get(|s| s.controls.language_index), 1);
    ui.set(|s, _| (s.recording, s.busy) = (false, false));
    ui.flip("screenshot-copy");
    assert!(ui.saved().screenshot_copy);
}

#[gpui::test]
fn a_disabled_region_screenshot_shows_its_reason(cx: &mut TestAppContext) {
    let mut ui = general(cx, "region", Settings::default());
    assert!(ui.cx.debug_bounds("region-reason").is_none());
    ui.set(|s, _| s.reasons = Reasons::new(no_region));
    ui.at("region-reason");
}

fn no_region(c: Capability) -> Support {
    match c {
        Capability::RegionScreenshot => Support::No("Not on this system"),
        other => yes(other),
    }
}

#[gpui::test]
fn long_linux_notes_wrap_inside_the_window(cx: &mut TestAppContext) {
    let mut ui = general(cx, "general-wrap", Settings::default());
    ui.set(|s, _| {
        s.portal_available = true;
        s.shortcuts_text = "Global shortcuts are off. Put a rs.recorder.Gpui.desktop file in ~/.local/share/applications whose Exec line starts this app, then restart it.".into();
    });
    let width = ui.cx.update(|window, _| window.viewport_size().width);
    for id in ["shortcuts-text", "screen-sharing-note"] {
        let b = ui.cx.debug_bounds(id).unwrap();
        assert!(b.right() <= width, "{id} ends at {:?}, the window at {width:?}", b.right());
    }
}
