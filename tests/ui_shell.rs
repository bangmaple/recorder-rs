//! Offscreen tests of the real `ui/app.slint` (software renderer, no window, no sound).
mod common;
use common::ui::{capture, click, hover, install_platform, window, Shot};
use slint::Model;
use std::cell::Cell;
use std::rc::Rc;

slint::slint! {
    import { Palette } from "std-widgets.slint";
    import { App, Pt } from "../ui/app.slint";
    export { App, Pt, Palette }
}

const W: u32 = 720;
const H: u32 = 520;

struct Fixture {
    ui: App,
    win: Rc<slint::platform::software_renderer::MinimalSoftwareWindow>,
}

impl Fixture {
    fn new(force: i32) -> Fixture {
        install_platform();
        let ui = App::new().expect("app");
        ui.show().expect("show");
        let win = window(W, H);
        // 1 = light, 2 = dark; the only place the color scheme is forced
        ui.global::<Palette>().set_color_scheme(if force == 1 { slint::language::ColorScheme::Light } else { slint::language::ColorScheme::Dark });
        Fixture { ui, win }
    }
    fn shot(&self) -> Shot {
        capture(self.ui.window(), &self.win, W, H)
    }
    /// Lays out (so the `*-at` positions are valid), then clicks the element centre.
    fn click(&self, at: impl Fn(&App) -> Pt) {
        self.shot();
        let p = at(&self.ui);
        click(&self.win, p.x, p.y);
        self.shot();
    }
}

fn counter(ui: &App) -> (Rc<Cell<u32>>, Rc<Cell<u32>>) {
    let settings = Rc::new(Cell::new(0));
    let toggles = Rc::new(Cell::new(0));
    let s = settings.clone();
    ui.on_settings_changed(move || s.set(s.get() + 1));
    let t = toggles.clone();
    ui.on_toggle_record(move || t.set(t.get() + 1));
    (settings, toggles)
}

#[test]
fn shell_renders_light_and_dark() {
    let light = Fixture::new(1).shot();
    let dark = Fixture::new(2).shot();
    for (name, shot) in [("light", &light), ("dark", &dark)] {
        assert_eq!((shot.width, shot.height), (W, H));
        let first = shot.pixel(0, 0);
        assert!(shot.rgba.chunks_exact(4).any(|p| [p[0], p[1], p[2]] != first), "{name} shell is blank");
    }
    assert!(dark.mean_luma() < light.mean_luma(), "dark {} light {}", dark.mean_luma(), light.mean_luma());
    assert!(dark.mean_luma() < 60.0 && light.mean_luma() > 190.0);
}

#[test]
fn rec_button_red_and_label_follows_recording() {
    let f = Fixture::new(1);
    f.ui.set_recording(false);
    let shot = f.shot();
    assert_eq!(f.ui.get_rec_label().as_str(), "REC");
    let p = f.ui.get_rec_at();
    let [r, g, b] = shot.pixel(p.x as u32, p.y as u32 - 14); // above the label glyphs
    for (got, want) in [(r, 220i32), (g, 38), (b, 38)] {
        assert!((got as i32 - want).abs() <= 12, "REC pixel {r},{g},{b} not near 220,38,38");
    }
    f.ui.set_recording(true);
    f.shot();
    assert_eq!(f.ui.get_rec_label().as_str(), "STOP");
}

#[test]
fn speaker_mic_toggles_map_to_audio_index() {
    let f = Fixture::new(1);
    let (changed, _) = counter(&f.ui);
    f.ui.set_audio_index(1);
    f.click(|ui| ui.get_mic_at());
    assert_eq!(f.ui.get_audio_index(), 3);
    f.click(|ui| ui.get_speaker_at());
    assert_eq!(f.ui.get_audio_index(), 2);
    f.click(|ui| ui.get_mic_at());
    assert_eq!(f.ui.get_audio_index(), 0);
    f.click(|ui| ui.get_speaker_at());
    assert_eq!(f.ui.get_audio_index(), 1);
    assert_eq!(changed.get(), 4, "each toggle emits settings-changed");
}

#[test]
fn faded_items_do_not_click() {
    let f = Fixture::new(1);
    let (changed, toggles) = counter(&f.ui);
    assert_eq!((f.ui.get_capture_mode(), f.ui.get_record_mode()), (0, 1));
    f.click(|ui| ui.get_hdmi_at());
    f.click(|ui| ui.get_game_at());
    assert_eq!(f.ui.get_capture_mode(), 0);
    for tile in [0, 2, 3, 4, 5] {
        f.click(move |ui| ui.get_tile_at().row_data(tile).expect("tile"));
        assert_eq!(f.ui.get_record_mode(), 1, "faded tile {tile} changed the mode");
    }
    f.click(|ui| ui.get_editor_at());
    assert_eq!(f.ui.get_page(), 0, "faded Editor row navigated");
    assert_eq!((changed.get(), toggles.get()), (0, 0));
}

#[test]
fn faded_hover_shows_tooltip() {
    let f = Fixture::new(1);
    let before = f.shot();
    let p = f.ui.get_hdmi_at();
    hover(&f.win, p.x, p.y);
    let during = f.shot();
    let differing = before.rgba.chunks_exact(4).zip(during.rgba.chunks_exact(4)).filter(|(a, b)| a != b).count();
    assert!(differing > 200, "no tooltip drawn over a faded item ({differing} px differ)");
    hover(&f.win, 2.0, H as f32 - 2.0);
    assert_eq!(f.shot().rgba, before.rgba, "tooltip did not go away");
}

#[test]
fn controls_disabled_while_busy_or_recording() {
    let f = Fixture::new(1);
    let (changed, toggles) = counter(&f.ui);

    // idle: REC works, navigation works
    f.click(|ui| ui.get_rec_at());
    assert_eq!(toggles.get(), 1);
    f.click(|ui| ui.get_general_at());
    assert_eq!(f.ui.get_page(), 1);
    f.ui.set_page(0);

    // recording: REC (=STOP) enabled, settings toggles not
    f.ui.set_recording(true);
    f.ui.set_audio_index(1);
    f.click(|ui| ui.get_rec_at());
    assert_eq!(toggles.get(), 2, "REC must stay enabled while recording");
    f.click(|ui| ui.get_mic_at());
    f.click(|ui| ui.get_speaker_at());
    assert_eq!((f.ui.get_audio_index(), changed.get()), (1, 0));

    // busy: nothing, not even REC
    f.ui.set_recording(false);
    f.ui.set_busy(true);
    f.click(|ui| ui.get_rec_at());
    f.click(|ui| ui.get_mic_at());
    f.click(|ui| ui.get_general_at());
    assert_eq!((toggles.get(), f.ui.get_audio_index(), f.ui.get_page()), (2, 1, 0));

    // idle again
    f.ui.set_busy(false);
    f.click(|ui| ui.get_mic_at());
    assert_eq!(f.ui.get_audio_index(), 3);
}

#[test]
fn get_started_snapshot_light_dark() {
    for (name, force) in [("light", 1), ("dark", 2)] {
        let f = Fixture::new(force);
        f.ui.set_summary("Fullscreen · 3840×2160 · 60 fps · HEVC".into());
        f.ui.set_status("Ready — F12 to record".into());
        f.ui.set_audio_index(1);
        f.shot().save_png(&format!("shell-get-started-{name}"));
    }
}
