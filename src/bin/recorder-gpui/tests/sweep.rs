//! Every settings page, light and dark, at both window sizes, plus the language switch.

use gpui::{px, size, Modifiers, Rgba, SharedString, TestAppContext};
use recorder::app::{
    editor::Edit,
    preview::Pixels,
    record::{FinishedKind, FinishedRec},
};
use recorder::meeting::MeetingApp;
use recorder::i18n::tr;
use recorder::settings::{Settings, SimpleMode, UiMode};

use super::{act, shell_window_sized, Ui};
use crate::{
    editor::{model::render_image, tests::fakes},
    nav::NAV,
    state::{AppState, Page},
    theme,
};

const PAGES: [(&str, Page); 8] = [
    ("home", Page::Home),
    ("games", Page::Games),
    ("agents", Page::Agents),
    ("meetings", Page::Meetings),
    ("general", Page::General),
    ("video", Page::Video),
    ("audio", Page::Audio),
    ("about", Page::About),
];
const SIZES: [(f32, f32); 3] = [(1280., 720.), (720., 520.), (640., 480.)];

fn long_status() -> SharedString {
    "error text that keeps on going "
        .repeat(10)
        .chars()
        .take(300)
        .collect::<String>()
        .into()
}

/// PNGs for a look beside the Slint renders: `<target>/tmp/gpui-renders`.
fn renders() -> std::path::PathBuf {
    let dir = std::env::var_os("CARGO_TARGET_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| "target".into())
        .join("tmp/gpui-renders");
    std::fs::create_dir_all(&dir).expect("renders folder");
    dir
}

#[test]
fn settings_pages_render_light_and_dark_at_both_sizes() {
    for (w, h) in SIZES {
        let (mut cx, window, ui) = shell_window_sized(w, h);
        for dark in [false, true] {
            for (name, page) in PAGES {
                act(&mut cx, window, |cx| {
                    theme::apply(cx, dark);
                    ui.state.update(cx, |s, cx| {
                        (s.page, s.recording, s.status) = (page, true, long_status());
                        cx.notify();
                    });
                });
                act(&mut cx, window, |cx| cx.refresh_windows());
                let image = cx.capture_screenshot(window).expect("screenshot");
                let mode = if dark { "dark" } else { "light" };
                image
                    .save(renders().join(format!("{name}-{mode}-{w}x{h}.png")))
                    .expect("png");
                let first = *image.get_pixel(0, 0);
                assert!(image.pixels().any(|p| *p != first), "{name} {mode}: blank");
                let luma: f64 = image
                    .pixels()
                    .map(|p| 0.299 * p[0] as f64 + 0.587 * p[1] as f64 + 0.114 * p[2] as f64)
                    .sum::<f64>()
                    / (image.width() * image.height()) as f64;
                let ok = if dark { 0.0..80.0 } else { 180.0..256.0 };
                assert!(ok.contains(&luma), "{name} {mode} {w}x{h}: mean luma {luma}");
            }
        }
    }
}

#[gpui::test]
fn page_area_stays_inside_the_window(cx: &mut TestAppContext) {
    let mut ui = Ui::new(cx, "sweep", Settings::default());
    for (w, h) in SIZES {
        ui.cx.simulate_resize(size(px(w), px(h)));
        for (_, page) in PAGES {
            ui.set(|s, _| (s.page, s.recording, s.status) = (page, true, long_status()));
            let area = ui.at("page");
            assert!(
                area.bottom() <= px(h) && area.size.height > px(200.),
                "{page:?} {area:?}"
            );
        }
    }
}

#[gpui::test]
fn language_switch_translates_and_redraws(cx: &mut TestAppContext) {
    let mut ui = Ui::new(cx, "french", Settings::default());
    ui.click("nav-General");
    ui.set(|s, cx| s.set_language(3, cx));
    assert_ne!(tr("Select screen"), "Select screen");
    ui.at("language");
    ui.set(|s, cx| s.set_language(1, cx));
    assert_eq!(tr("Select screen"), "Select screen");
}

const EDITOR_SIZES: [(f32, f32); 3] = [(640., 480.), (720., 520.), (1100., 720.)];

/// Three clips, the first cut into parts with one removed, a gradient for a picture.
fn load(s: &mut AppState, cx: &mut gpui::Context<AppState>) {
    s.open_editor(
        ["/v/2026-10-24 03-31-12.mp4", "/v/intro.mp4", "/v/a-rather-long-recording-name.mkv"]
            .map(Into::into)
            .into(),
        cx,
    );
}

fn cut(s: &mut AppState, cx: &mut gpui::Context<AppState>) {
    for at in [0.3, 0.6, 0.8] {
        s.edit_session(Edit::Seek(at), cx);
        s.edit_session(Edit::Split, cx);
    }
    s.edit_session(Edit::RemoveSegment(1), cx);
    s.edit_session(Edit::Seek(0.7), cx);
    let rgba = (0..320 * 180).flat_map(|i| [(i % 320 * 255 / 320) as u8, (i / 320) as u8, 128, 255]).collect();
    s.ed.image = Some(render_image(&Pixels {
        width: 320,
        height: 180,
        rgba,
    }));
}

#[test]
fn editor_renders_light_and_dark() {
    for (w, h) in EDITOR_SIZES {
        let (mut cx, window, ui) = shell_window_sized(w, h);
        let shot = |cx: &mut gpui::HeadlessAppContext, state: &str| {
            for dark in [false, true] {
                act(cx, window, |cx| {
                    theme::apply(cx, dark);
                    cx.refresh_windows();
                });
                let image = cx.capture_screenshot(window).expect("screenshot");
                let mode = if dark { "dark" } else { "light" };
                image
                    .save(renders().join(format!("editor-{state}-{mode}-{w}x{h}.png")))
                    .expect("png");
                let first = *image.get_pixel(0, 0);
                assert!(image.pixels().any(|p| *p != first), "{state} {mode} {w}x{h}: blank");
            }
        };
        let step = |cx: &mut gpui::HeadlessAppContext, f: fn(&mut AppState, &mut gpui::Context<AppState>)| {
            act(cx, window, |cx| {
                ui.state.update(cx, |s, cx| {
                    f(s, cx);
                    cx.notify();
                })
            });
            // the side column follows the page width one frame later
            act(cx, window, |cx| cx.refresh_windows());
        };
        step(&mut cx, |s, _| {
            s.ed.deps = fakes();
            s.page = Page::Editor;
        });
        shot(&mut cx, "empty");
        step(&mut cx, load);
        step(&mut cx, cut);
        shot(&mut cx, "loaded");
        step(&mut cx, |s, _| {
            let v = &mut s.ed.export.view;
            (v.exporting, v.progress, v.stage) = (true, 0.4, "Encoding 40%".into());
        });
        shot(&mut cx, "exporting");
        step(&mut cx, |s, _| {
            let v = &mut s.ed.export.view;
            (v.exporting, v.failed) = (false, true);
            v.result = "Export failed: ffmpeg exited with code 1: Invalid argument while opening the encoder".into();
        });
        shot(&mut cx, "failed");
        step(&mut cx, |s, cx| {
            s.ed.export.view.result.clear();
            s.open_editor(vec!["/v/other.mp4".into()], cx);
        });
        // the dialog fades in
        cx.advance_clock(std::time::Duration::from_secs(1));
        shot(&mut cx, "replace");
    }
}

/// Every part of `ids` is painted wholly inside a `w` by `h` window.
pub(super) fn inside(ui: &mut Ui, w: f32, h: f32, ids: &[&'static str]) {
    for id in ids {
        let b = ui.at(id);
        assert!(
            b.left() >= px(0.) && b.top() >= px(0.) && b.right() <= px(w) && b.bottom() <= px(h),
            "{id} {b:?} at {w}x{h}"
        );
    }
}

#[gpui::test]
fn dialog_buttons_stay_inside_small_and_large_windows(cx: &mut TestAppContext) {
    let mut ui = Ui::new(cx, "dialogs-sweep", Settings::default());
    for (w, h) in [(640., 480.), (1280., 720.)] {
        ui.cx.simulate_resize(size(px(w), px(h)));
        ui.set(|s, cx| {
            s.videos.confirm = Some((0, "a-rather-long-recording-name ".repeat(6)));
            cx.notify();
        });
        inside(&mut ui, w, h, &["delete-dialog", "delete-cancel", "delete-ok"]);
        ui.set(|s, cx| {
            (s.videos.confirm, s.meeting_notice_open) = (None, true);
            cx.notify();
        });
        inside(&mut ui, w, h, &["meeting-notice", "notice-ok"]);
        ui.set(|s, cx| {
            (s.meeting_notice_open, s.meetings.prompt) = (false, Some(MeetingApp::Teams));
            cx.notify();
        });
        inside(&mut ui, w, h, &["meeting-never", "meeting-not-now", "meeting-record"]);
        ui.set(|s, cx| {
            s.meetings.prompt = None;
            cx.notify();
        });
    }
}

/// WCAG contrast of `text` on `fill`, both laid over `under`.
fn contrast(text: Rgba, fill: Rgba, under: Rgba) -> f32 {
    let luminance = |c: Rgba| {
        let f = |v: f32| if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
        0.2126 * f(c.r) + 0.7152 * f(c.g) + 0.0722 * f(c.b)
    };
    let back = under.blend(fill);
    let (a, b) = (luminance(back.blend(text)), luminance(back));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

#[gpui::test]
fn dialog_button_text_reads_in_both_themes(cx: &mut TestAppContext) {
    let ui = Ui::new(cx, "contrast", Settings::default());
    for dark in [false, true] {
        ui.cx.update(|_, cx| {
            theme::apply(cx, dark);
            let t = theme::current(cx);
            for (look, text, fill) in [
                ("outline", t.foreground, t.card),
                ("primary", t.primary_foreground, t.primary),
                ("danger", t.on_accent, t.rec),
            ] {
                let ratio = contrast(text, fill, t.card);
                assert!(ratio >= 4.5, "{look} dark={dark}: {ratio}");
            }
        });
    }
}

/// Every screen of the two layouts, each with the controls a click reaches on it.
#[derive(Clone, Copy, Debug)]
enum View {
    Panel(SimpleMode),
    Gear,
    Setup(u8),
    Card,
    Page(Page),
    /// The editor with three clips loaded.
    Clips,
}

const SIMPLE_VIEWS: [View; 8] = [
    View::Panel(SimpleMode::Test),
    View::Panel(SimpleMode::Meeting),
    View::Panel(SimpleMode::Audio),
    View::Gear,
    View::Setup(0),
    View::Setup(1),
    View::Setup(2),
    View::Card,
];
const ADVANCED_VIEWS: [View; 10] = [
    View::Page(Page::Home),
    View::Page(Page::Games),
    View::Page(Page::Agents),
    View::Page(Page::Meetings),
    View::Page(Page::General),
    View::Page(Page::Video),
    View::Page(Page::Audio),
    View::Page(Page::About),
    View::Page(Page::Editor),
    View::Clips,
];
/// The window's minimum, and the smallest size the full layout is laid out for.
const SIMPLE_SMALL: (f32, f32) = (320., 400.);
const ADVANCED_SMALL: (f32, f32) = (640., 480.);
/// English, French, Japanese, Vietnamese, Chinese in the language list.
const LANGUAGES: std::ops::RangeInclusive<i32> = 1..=5;

/// Puts `view` up; `recording` is a file for the finished card.
fn show(s: &mut AppState, view: View, recording: &std::path::Path, cx: &mut gpui::Context<AppState>) {
    // detection, turned on for the meetings page, would lay its first-time notice over the next views
    (s.gear_open, s.setup, s.finished, s.meeting_notice_open) = (false, None, None, false);
    s.camera_present = true;
    match view {
        View::Panel(mode) => {
            s.store.stash.simple_mode = mode;
            s.apply_simple(cx);
            s.simple_has_last = true;
        }
        View::Gear => s.gear_open = true,
        View::Setup(step) => s.setup = Some(step),
        View::Card => {
            s.store.stash.simple_mode = SimpleMode::Test;
            s.apply_simple(cx);
            let rec = FinishedRec { path: recording.into(), kind: FinishedKind::Screen, warning: None };
            s.show_finished(rec);
            s.finished.as_mut().expect("card").more = true;
        }
        View::Page(page) => {
            s.page = page;
            // the app lists are disabled without it
            s.controls.meeting_detect = page == Page::Meetings;
        }
        View::Clips => {
            s.ed.deps = fakes();
            if s.ed.editor.view().is_none() {
                load(s, cx);
            }
            s.page = Page::Editor;
        }
    }
    cx.notify();
}

fn controls(view: View) -> Vec<&'static str> {
    const PANEL: [&str; 8] = [
        "simple-mic", "simple-sound", "simple-gear", "simple-mode-test", "simple-mode-meeting", "simple-mode-audio",
        "simple-rec", "simple-shot",
    ];
    const BAR: [&str; 12] = [
        "seg-screen", "seg-hdmi", "seg-game", "seg-audio", "webcam", "speaker", "mic", "clicks", "text", "rec", "shot",
        "nav-simple",
    ];
    let panel = |extra: &[&'static str]| [&PANEL[..], extra].concat();
    let page = |extra: &[&'static str]| {
        let nav = NAV.map(|(name, ..)| &*Box::leak(format!("nav-{name}").into_boxed_str()));
        [&BAR[..], &nav[..], extra].concat()
    };
    match view {
        View::Panel(SimpleMode::Audio) => panel(&["simple-last", "simple-advanced-dismiss"]),
        View::Panel(_) => panel(&["simple-webcam", "simple-target", "simple-last", "simple-advanced-dismiss"]),
        View::Gear => vec!["gear-language", "gear-browse", "gear-advanced", "gear-close"],
        View::Setup(0) => vec!["setup-language", "setup-skip", "setup-next"],
        View::Setup(1) => vec!["mic-select", "setup-back", "setup-skip", "setup-next"],
        View::Setup(_) => vec!["setup-browse", "setup-back", "setup-skip", "setup-next"],
        View::Card => vec![
            "finished-play", "finished-folder", "finished-copy-file", "finished-more", "finished-dismiss",
            "finished-pass", "finished-fail", "finished-note", "finished-edit", "finished-transcript",
            "finished-shrink", "finished-copy-path", "finished-workflow",
        ],
        View::Page(Page::Home) => page(&["tile-0", "tile-1", "tile-2", "tile-3", "tile-4", "tile-5"]),
        View::Page(Page::General) => page(&["browse", "language", "after", "general-workflows", "auto-transcript", "screenshot-copy"]),
        View::Page(Page::Video) => page(&["clicks-switch", "webcam-switch", "webcam-preview", "text-switch"]),
        View::Page(Page::Audio) => page(&["source", "mic-select"]),
        View::Page(Page::Agents) => page(&["agents-copy"]),
        View::Page(Page::Meetings) => page(&["meeting-detect", "meeting-teams", "meeting-zoom", "meeting-meet", "meeting-audio"]),
        View::Page(Page::Editor) => page(&["editor-empty-add"]),
        View::Page(_) => page(&[]),
        View::Clips => page(&["clip-0", "clip-0-remove", "clip-0-right", "clip-1-left"]),
    }
}

fn a_recording(tag: &str) -> std::path::PathBuf {
    let path = super::temp_settings(tag).with_file_name("a.mp4");
    std::fs::write(&path, b"data").expect("recording");
    path
}

fn mean_luma(image: &image::RgbaImage) -> f64 {
    image
        .pixels()
        .map(|p| 0.299 * p[0] as f64 + 0.587 * p[1] as f64 + 0.114 * p[2] as f64)
        .sum::<f64>()
        / (image.width() * image.height()) as f64
}

/// Every view in every language, light and dark.
fn render_all(views: &[View], (w, h): (f32, f32), ui_mode: UiMode, tag: &str) {
    let recording = a_recording(tag);
    let (mut cx, window, ui) = shell_window_sized(w, h);
    act(&mut cx, window, |cx| {
        ui.state.update(cx, |s, _| {
            super::inert(s, &ui.path);
            s.store.stash.ui_mode = ui_mode;
        })
    });
    for &view in views {
        for language in LANGUAGES {
            act(&mut cx, window, |cx| {
                ui.state.update(cx, |s, cx| {
                    s.set_language(language, cx);
                    show(s, view, &recording, cx);
                })
            });
            let mut luma = [0.; 2];
            for dark in [false, true] {
                act(&mut cx, window, |cx| {
                    theme::apply(cx, dark);
                    cx.refresh_windows();
                });
                let image = cx.capture_screenshot(window).expect("screenshot");
                let name = format!("sweep-{view:?}-{language}-{}", if dark { "dark" } else { "light" });
                image.save(renders().join(format!("{name}.png"))).expect("png");
                let first = *image.get_pixel(0, 0);
                assert!(image.pixels().any(|p| *p != first), "{name}: blank");
                luma[dark as usize] = mean_luma(&image);
            }
            assert!(luma[1] < 80. && luma[0] > luma[1] + 50., "{view:?} {language}: light, dark = {luma:?}");
        }
    }
    act(&mut cx, window, |cx| ui.state.update(cx, |s, cx| s.set_language(1, cx)));
}

#[test]
fn simple_views_render_in_every_language_and_theme() {
    render_all(&SIMPLE_VIEWS, SIMPLE_SMALL, UiMode::Simple, "sweep-render-simple");
}

#[test]
fn advanced_pages_render_in_every_language_and_theme() {
    render_all(&ADVANCED_VIEWS, ADVANCED_SMALL, UiMode::Advanced, "sweep-render-advanced");
}

/// Sideways every control is inside the window; what is below the edge is reached by scrolling.
fn fit_all(ui: &mut Ui, views: &[View], (w, h): (f32, f32), recording: &std::path::Path) {
    let mut wrong = Vec::new();
    for &view in views {
        for language in LANGUAGES {
            ui.cx.simulate_resize(size(px(w), px(h)));
            ui.set(|s, cx| {
                s.set_language(language, cx);
                show(s, view, recording, cx);
            });
            // text that must wrap rather than be cut off
            let text: &[&'static str] = match view {
                View::Setup(2) => &["hotkey-starts", "hotkey-pause"],
                _ => &[],
            };
            // the toolbar's segments stay clear of the toggles beside them
            if let (Some(audio), Some(webcam)) = (ui.cx.debug_bounds("seg-audio"), ui.cx.debug_bounds("webcam")) {
                if audio.right() > webcam.left() {
                    wrong.push(format!("{view:?} lang {language}: the audio segment covers the webcam toggle"));
                }
            }
            for id in controls(view).into_iter().chain(text.iter().copied()) {
                match ui.cx.debug_bounds(id) {
                    Some(b) if b.left() >= px(0.) && b.right() <= px(w) => {}
                    other => wrong.push(format!("{view:?} lang {language}: {id} {other:?}")),
                }
            }
        }
    }
    ui.set(|s, cx| s.set_language(1, cx));
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A press without a release focuses what a click would, and does nothing else. It must be a Tab stop.
fn tab_all(ui: &mut Ui, views: &[View], (w, h): (f32, f32), recording: &std::path::Path) {
    let mut wrong = Vec::new();
    for &view in views {
        ui.cx.simulate_resize(size(px(w), px(h)));
        ui.set(|s, cx| show(s, view, recording, cx));
        let mut stops = Vec::new();
        ui.cx.update(|window, cx| window.blur(cx));
        for _ in 0..90 {
            ui.cx.simulate_keystrokes("tab");
            ui.cx.run_until_parked();
            let at = ui.cx.update(|window, cx| window.focused(cx));
            if at.is_some() && !stops.contains(&at) {
                stops.push(at);
            }
        }
        // gpui-component's buttons are tab stops by default but a press does not focus them, so this cannot
        // tell; `target_chip_lists_only_supported` opens one with Tab and Enter
        const BUTTONS: [&str; 4] = ["simple-target", "browse", "webcam-preview", "editor-empty-add"];
        assert!(stops.len() > 2, "{view:?}: Tab is stuck");
        for id in controls(view).into_iter().filter(|id| !BUTTONS.contains(id)) {
            ui.set(|s, cx| show(s, view, recording, cx));
            // the card is built again by `show`: its handles stay, being keyed by element
            ui.cx.update(|window, cx| window.blur(cx));
            ui.cx.run_until_parked();
            let at = ui.at(id).center();
            ui.cx.simulate_mouse_down(at, gpui::MouseButton::Left, Modifiers::default());
            ui.cx.run_until_parked();
            let focused = ui.cx.update(|window, cx| window.focused(cx));
            ui.cx.simulate_mouse_up(gpui::point(px(1.), px(1.)), gpui::MouseButton::Left, Modifiers::default());
            ui.cx.run_until_parked();
            if focused.is_none() || !stops.contains(&focused) {
                wrong.push(format!("{view:?}: {id}"));
            }
        }
    }
    assert!(wrong.is_empty(), "not reachable by Tab:\n{}", wrong.join("\n"));
}

#[gpui::test]
fn simple_views_fit_and_tab_reaches_every_control(cx: &mut TestAppContext) {
    let recording = a_recording("sweep-simple-rec");
    let mut ui = Ui::saved_as(cx, "sweep-simple", Some(Settings::default()));
    fit_all(&mut ui, &SIMPLE_VIEWS, SIMPLE_SMALL, &recording);
    tab_all(&mut ui, &SIMPLE_VIEWS, (360., 1200.), &recording);
}

#[gpui::test]
fn advanced_pages_fit_and_tab_reaches_every_control(cx: &mut TestAppContext) {
    let recording = a_recording("sweep-advanced-rec");
    let mut ui = Ui::new(cx, "sweep-advanced", Settings::default());
    fit_all(&mut ui, &ADVANCED_VIEWS, ADVANCED_SMALL, &recording);
    tab_all(&mut ui, &ADVANCED_VIEWS, (1280., 2000.), &recording);
}
