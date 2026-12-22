//! Every settings page, light and dark, at both window sizes, plus the language switch.

use gpui::{px, size, SharedString, TestAppContext};
use recorder::app::{editor::Edit, preview::Pixels};
use recorder::i18n::tr;
use recorder::settings::Settings;

use super::{act, shell_window_sized, Ui};
use crate::{
    editor::{model::render_image, tests::fakes},
    state::{AppState, Page},
    theme,
};

const PAGES: [(&str, Page); 4] = [
    ("general", Page::General),
    ("video", Page::Video),
    ("audio", Page::Audio),
    ("about", Page::About),
];
const SIZES: [(f32, f32); 2] = [(720., 520.), (640., 480.)];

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
