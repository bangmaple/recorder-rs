//! Every settings page, light and dark, at both window sizes, plus the language switch.

use gpui::{px, size, SharedString, TestAppContext};
use recorder::i18n::tr;
use recorder::settings::Settings;

use super::{act, shell_window_sized, Ui};
use crate::{state::Page, theme};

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
