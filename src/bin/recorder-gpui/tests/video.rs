//! The Video page.

use gpui::{px, size, TestAppContext};
use recorder::app::caps::Reasons;
use recorder::platform::caps::{Capability, Support};
use recorder::settings::{Codec, Settings};

use super::Ui;

fn video<'a>(cx: &'a mut TestAppContext, tag: &str, height: f32) -> Ui<'a> {
    let mut ui = Ui::new(cx, tag, Settings::default());
    ui.click("nav-Video");
    ui.cx.simulate_resize(size(px(720.), px(height)));
    ui.cx.run_until_parked();
    ui
}

/// Tall enough to show the whole page.
const ALL: f32 = 1400.;

#[gpui::test]
fn selects_save_their_index(cx: &mut TestAppContext) {
    let mut ui = video(cx, "selects", ALL);
    ui.set(|s, cx| s.edit(cx, |c| c.codec_index = 0));
    ui.pick_next("codec");
    assert_eq!(ui.get(|s| s.controls.codec_index), 1);
    assert_eq!(ui.saved().codec, Codec::H264);
    for (select, get) in [
        (
            "quality",
            (|c| c.quality_index) as fn(&recorder::app::settings::Controls) -> i32,
        ),
        ("fps", |c| c.fps_index),
        ("encoder", |c| c.encoder_index),
    ] {
        ui.set(|s, cx| {
            s.edit(cx, |c| {
                c.quality_index = 0;
                c.fps_index = 0;
                c.encoder_index = 0;
            })
        });
        ui.pick_next(select);
        assert_eq!(ui.get(|s| get(&s.controls)), 1, "{select}");
    }
    ui.set(|s, cx| s.edit(cx, |c| c.webcam = true));
    ui.pick_next("webcam-shape");
    assert_eq!(ui.get(|s| s.controls.webcam_shape_index), 1);
}

#[gpui::test]
fn picking_the_current_value_emits_nothing(cx: &mut TestAppContext) {
    let mut ui = video(cx, "same", ALL);
    let before = ui.saved();
    ui.click("codec");
    ui.cx.simulate_keystrokes("enter");
    ui.cx.run_until_parked();
    assert_eq!(ui.saved(), before);
}

#[gpui::test]
fn open_select_is_locked_when_recording_starts(cx: &mut TestAppContext) {
    let mut ui = video(cx, "open", ALL);
    ui.click("codec");
    ui.at("row-1");
    ui.set(|s, _| s.recording = true);
    ui.set(|_, _| ());
    assert!(ui.cx.debug_bounds("row-1").is_none(), "the menu stays open");
    let before = ui.get(|s| s.controls.clone());
    ui.cx.simulate_keystrokes("down enter");
    ui.cx.run_until_parked();
    assert!(ui.get(|s| s.controls == before));
}

#[gpui::test]
fn settings_disabled_while_recording_or_busy(cx: &mut TestAppContext) {
    let mut ui = video(cx, "video-locked", ALL);
    ui.set(|s, cx| s.edit(cx, |c| (c.clicks, c.webcam, c.text_overlay) = (true, true, true)));
    for (recording, busy) in [(true, false), (false, true)] {
        ui.set(|s, _| (s.recording, s.busy) = (recording, busy));
        let before = ui.get(|s| s.controls.clone());
        for select in [
            "engine",
            "codec",
            "quality",
            "fps",
            "encoder",
            "webcam-size",
            "text-corner",
        ] {
            ui.pick_next(select);
        }
        for switch in [
            "clicks-switch",
            "highlight",
            "webcam-switch",
            "mirror",
            "text-switch",
            "clock",
        ] {
            ui.flip(switch);
        }
        assert!(ui.get(|s| s.controls == before));
        assert!(ui.hover_shows("encoder", "hint"), "encoder row while locked");
    }
}

#[gpui::test]
fn click_toggle_maps_to_clicks_and_locks_while_recording(cx: &mut TestAppContext) {
    let mut ui = video(cx, "clicks", ALL);
    ui.set(|s, cx| s.edit(cx, |c| (c.clicks, c.click_highlight) = (false, false)));
    ui.flip("highlight");
    assert!(!ui.get(|s| s.controls.click_highlight), "needs the ripples");
    ui.flip("clicks-switch");
    ui.flip("highlight");
    assert!(ui.saved().clicks && ui.saved().click_highlight);
    ui.set(|s, _| s.recording = true);
    ui.flip("clicks-switch");
    assert!(ui.get(|s| s.controls.clicks));
}

#[gpui::test]
fn webcam_toggle_maps_and_locks_without_camera_or_while_recording(cx: &mut TestAppContext) {
    let mut ui = video(cx, "webcam", ALL);
    ui.flip("webcam-switch");
    assert!(ui.get(|s| s.controls.webcam));
    for (present, recording) in [(false, false), (true, true)] {
        ui.set(|s, _| (s.camera_present, s.recording) = (present, recording));
        ui.flip("webcam-switch");
        assert!(ui.get(|s| s.controls.webcam));
        assert!(ui.hover_shows("webcam-switch", "hint"));
    }
}

/// Tabs through the page at the minimum size until `target` is inside the page area.
fn tab_reveals(ui: &mut Ui, target: &'static str) -> bool {
    ui.cx.simulate_resize(size(px(640.), px(480.)));
    ui.cx.run_until_parked();
    let inside = |ui: &mut Ui| {
        let (page, at) = (ui.at("page"), ui.at(target));
        at.top() >= page.top() && at.bottom() <= page.bottom()
    };
    assert!(!inside(ui), "{target} is visible without scrolling");
    (0..40).any(|_| {
        ui.cx.simulate_keystrokes("tab");
        ui.cx.run_until_parked();
        inside(ui)
    })
}

#[gpui::test]
fn video_page_scrolls_and_tab_reveals_mouse_section(cx: &mut TestAppContext) {
    let mut ui = video(cx, "tab-mouse", 520.);
    ui.set(|s, cx| s.edit(cx, |c| c.clicks = true));
    assert!(tab_reveals(&mut ui, "highlight"));
}

#[gpui::test]
fn video_page_tab_reveals_webcam_section(cx: &mut TestAppContext) {
    let mut ui = video(cx, "tab-webcam", 520.);
    assert!(tab_reveals(&mut ui, "mirror"));
}

#[gpui::test]
fn text_counter_counts_clusters_and_never_goes_negative(cx: &mut TestAppContext) {
    let mut ui = video(cx, "counter", ALL);
    ui.at("chars-left-120");
    ui.set(|s, _| s.controls.overlay_text = "e\u{301}👨‍👩‍👧".into());
    ui.at("chars-left-118");
    ui.set(|s, _| s.controls.overlay_text = "a".repeat(130));
    ui.at("chars-left-0");
}

#[gpui::test]
fn overlay_text_saved_on_enter_or_focus_loss_only(cx: &mut TestAppContext) {
    let mut ui = video(cx, "overlay", ALL);
    ui.set(|s, cx| s.edit(cx, |c| c.text_overlay = true));
    ui.click("overlay-text");
    ui.cx.simulate_input("Li\u{202E}ve");
    ui.cx.run_until_parked();
    ui.set(|s, cx| s.edit(cx, |c| c.overlay_clock = !c.overlay_clock));
    assert_eq!(ui.saved().overlay_text, "", "typing alone saves nothing");
    ui.cx.simulate_keystrokes("enter");
    ui.cx.run_until_parked();
    assert_eq!(ui.saved().overlay_text, "Live");
    ui.at("chars-left-116");
    ui.cx.simulate_input("!");
    ui.cx.update(|window, cx| window.blur(cx));
    ui.cx.run_until_parked();
    assert_eq!(ui.saved().overlay_text, "Live!");
}

#[gpui::test]
fn a_section_with_a_capability_reason_is_locked_and_says_why(cx: &mut TestAppContext) {
    let mut ui = video(cx, "video-caps", ALL);
    ui.set(|s, _| s.reasons = Reasons::new(|_| Support::No("Not on this system")));
    ui.at("engine-reason");
    let before = ui.get(|s| s.controls.clone());
    for switch in ["clicks-switch", "webcam-switch", "text-switch"] {
        ui.flip(switch);
        assert!(ui.hover_shows(switch, "hint"), "{switch}");
    }
    assert!(ui.get(|s| s.controls == before));
}

#[gpui::test]
fn the_overlay_text_field_says_why_it_is_locked(cx: &mut TestAppContext) {
    let mut ui = video(cx, "overlay-hint", ALL);
    ui.set(|s, _| {
        s.reasons = Reasons::new(|c| match c {
            Capability::TextOverlay => Support::No("Text overlays are only available on Windows"),
            _ => Support::Yes,
        })
    });
    ui.at("overlay-text");
    assert!(ui.hover_shows("text-field", "hint"), "a locked text field has a hint");
}

#[gpui::test]
fn av1_is_offered_only_after_a_working_trial_encode(cx: &mut TestAppContext) {
    let mut ui = video(cx, "av1", ALL);
    ui.set(|s, cx| {
        s.codec_caps.av1_record = true;
        s.edit(cx, |c| c.codec_index = 1);
    });
    ui.pick_next("codec");
    assert_eq!(ui.saved().codec, Codec::Av1);
}

#[test]
fn codec_labels_follow_the_probe() {
    use crate::pages::video::codec_labels;
    use recorder::engine::ffmpeg::CodecCaps;
    let none = CodecCaps::default();
    assert_eq!(codec_labels(none, true, 0).len(), 2);
    assert_eq!(codec_labels(none, false, 2).len(), 3, "a saved AV1 stays selectable");
    let cpu = CodecCaps { software_only: true, ..none };
    assert_eq!(codec_labels(cpu, true, 0)[0], "Automatic (H.264 on CPU)");
    assert_eq!(codec_labels(cpu, false, 0)[0], "HEVC (smaller)");
}

#[gpui::test]
fn the_overlay_text_box_takes_the_row(cx: &mut TestAppContext) {
    let mut ui = video(cx, "text-width", ALL);
    let input = ui.at("overlay-text");
    assert!(input.size.width >= px(300.), "{input:?}");
}

#[gpui::test]
fn a_long_engine_reason_wraps_instead_of_being_cut_off(cx: &mut TestAppContext) {
    let mut ui = video(cx, "reason-wrap", ALL);
    ui.set(|s, _| {
        s.reasons = Reasons::new(|c| match c {
            Capability::NativeEngine => Support::No("The native engine is not available on macOS"),
            _ => Support::Yes,
        })
    });
    let (window, reason) = (ui.cx.update(|window, _| window.viewport_size()), ui.at("engine-reason"));
    assert!(reason.right() <= window.width - px(12.), "{reason:?} in {window:?}");
}
