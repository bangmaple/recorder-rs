//! Offscreen tests of the real `ui/app.slint` (software renderer, no window, no sound).
mod common;
use common::ui::{capture, click, hover, install_platform, window, Shot};
use slint::Model;
use slint::ComponentHandle as _;
use std::cell::Cell;
use std::rc::Rc;

slint::slint! {
    import { Palette } from "std-widgets.slint";
    import { App, Pt, PickRow, DeviceState, SelectItem } from "../ui/app.slint";
    import { NotYetState } from "../ui/components/not-yet.slint";
    import { Caps } from "../ui/caps.slint";
    import { AreaSelectWindow, AreaOutlineWindow } from "../ui/area-select.slint";
    export { App, Pt, PickRow, Palette, NotYetState, Caps, AreaSelectWindow, AreaOutlineWindow, DeviceState, SelectItem }
}

const W: u32 = 720;
const H: u32 = 520;

struct Fixture {
    ui: App,
    size: (u32, u32),
    win: Rc<slint::platform::software_renderer::MinimalSoftwareWindow>,
}

impl Fixture {
    fn new(force: i32) -> Fixture {
        Fixture::sized(force, W, H)
    }
    fn sized(force: i32, w: u32, h: u32) -> Fixture {
        install_platform();
        let ui = App::new().expect("app");
        ui.show().expect("show");
        let win = window(w, h);
        // 1 = light, 2 = dark; the only place the color scheme is forced
        ui.global::<Palette>().set_color_scheme(if force == 1 { slint::language::ColorScheme::Light } else { slint::language::ColorScheme::Dark });
        Fixture { ui, size: (w, h), win }
    }
    fn shot(&self) -> Shot {
        capture(self.ui.window(), &self.win, self.size.0, self.size.1)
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
fn audio_tile_picks_audio_mode() {
    let f = Fixture::new(1);
    f.click(|ui| ui.get_tile_at().row_data(5).expect("tile"));
    assert_eq!(f.ui.get_record_mode(), 5);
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
    f.click(|ui| ui.get_tab_at().row_data(1).expect("tab"));
    assert_eq!((toggles.get(), f.ui.get_audio_index(), f.ui.get_page(), f.ui.get_home_tab()), (2, 1, 0, 0));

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

#[test]
fn tabs_switch_and_faded_tabs_stay() {
    let f = Fixture::new(1);
    let bg = f.shot().pixel(700, 500);
    let tile = |f: &Fixture| {
        let p = f.ui.get_tile_at().row_data(1).expect("tile");
        f.shot().pixel(p.x as u32, p.y as u32 - 20) // inside the Fullscreen tile, above its label
    };
    assert_ne!(tile(&f), bg, "Get Started tiles not drawn");
    f.click(|ui| ui.get_tab_at().row_data(1).expect("tab"));
    assert_eq!(f.ui.get_home_tab(), 1);
    assert_eq!(tile(&f), bg, "Videos tab still shows the tiles");
    for built in [2usize, 3] {
        f.click(move |ui| ui.get_tab_at().row_data(built).expect("tab"));
        assert_eq!(f.ui.get_home_tab(), built as i32, "Images/Audios tab {built} is selectable");
    }
    f.click(|ui| ui.get_tab_at().row_data(0).expect("tab"));
    assert_eq!(f.ui.get_home_tab(), 0);
}

#[test]
fn locked_toggles_have_a_tooltip_and_unbuilt_ones_keep_theirs() {
    let f = Fixture::new(1);
    f.shot();
    let tip = || (f.ui.global::<NotYetState>().get_visible(), f.ui.global::<NotYetState>().get_text().to_string());
    let hover_at = |p: Pt| {
        hover(&f.win, p.x, p.y);
        f.shot();
    };
    hover_at(f.ui.get_mic_at());
    assert!(!tip().0, "idle mic toggle must not show a tooltip");
    f.ui.set_recording(true);
    f.shot();
    hover(&f.win, 1.0, 1.0);
    hover_at(f.ui.get_mic_at());
    assert_eq!(tip(), (true, "Locked while recording".to_string()));
    hover(&f.win, 1.0, 1.0);
    f.ui.set_recording(false);
    f.ui.set_busy(true);
    f.shot();
    hover_at(f.ui.get_speaker_at());
    assert_eq!(tip(), (true, "Locked while working".to_string()));
    f.ui.set_busy(false);
    hover(&f.win, 1.0, 1.0);
    f.shot();
    hover_at(f.ui.get_tile_at().row_data(5).expect("tile"));
    assert!(!tip().0, "live audio tile must not show a tooltip");
    hover(&f.win, 1.0, 1.0);
    f.ui.set_record_mode(3);
    f.shot();
    hover_at(f.ui.get_mic_at());
    assert_eq!(tip(), (true, "Device mode records the device's audio".to_string()));
}

#[test]
fn long_status_has_full_text_tooltip() {
    let long: String = "error text that keeps on going ".repeat(10).chars().take(300).collect();
    assert_eq!(long.chars().count(), 300);
    for (w, h) in [(720, 520), (640, 480)] {
        let f = Fixture::sized(1, w, h);
        f.ui.set_summary("Fullscreen · 3840×2160 · 60 fps · HEVC".into());
        f.ui.set_status("Ready — F12 to record".into());
        f.shot();
        assert_eq!(f.ui.get_status_row_height(), 40.0, "short status must keep the compact row");
        let p = f.ui.get_status_at();
        hover(&f.win, p.x, p.y);
        f.shot();
        assert!(!f.ui.global::<NotYetState>().get_visible(), "short status must not show a tooltip");
        hover(&f.win, 1.0, h as f32 - 1.0);

        f.ui.set_summary("summary ".repeat(25).trim_end().into()); // 200 chars must not squeeze the status out
        f.ui.set_status(long.as_str().into());
        f.ui.set_recording(true);
        f.shot();
        let (row, text_bottom, row_bottom) = (f.ui.get_status_row_height(), f.ui.get_status_text_bottom(), f.ui.get_status_row_bottom());
        assert!(row > 40.0 && row <= 72.0, "{w}x{h}: status row {row}px did not grow within 40..72");
        assert!(text_bottom <= row_bottom, "{w}x{h}: status text ({text_bottom}) overflows its row ({row_bottom})");
        assert!(row_bottom <= h as f32, "{w}x{h}: status row leaves the window");
        assert!(f.ui.get_status_text_width() >= 150.0, "{w}x{h}: status text squeezed to {}px", f.ui.get_status_text_width());
        let p = f.ui.get_status_at();
        hover(&f.win, p.x, p.y);
        f.shot();
        let state = f.ui.global::<NotYetState>();
        assert!(state.get_visible(), "{w}x{h}: no tooltip over a truncated status");
        assert_eq!(state.get_text().as_str(), long, "{w}x{h}: tooltip is not the full status");
        let edge = f.ui.get_tip_edge();
        assert!(edge.x <= w as f32 && edge.y <= h as f32, "{w}x{h}: tooltip leaves the window ({}, {})", edge.x, edge.y);
        assert!(edge.x > 0.0 && edge.y > 0.0);
    }
}

#[test]
fn home_fits_at_minimum_size() {
    let long: String = "error text that keeps on going ".repeat(10).chars().take(300).collect();
    for (name, force) in [("light", 1), ("dark", 2)] {
        let f = Fixture::sized(force, 640, 480);
        f.ui.set_summary("summary ".repeat(25).trim_end().into());
        f.ui.set_status(long.as_str().into());
        f.ui.set_recording(true);
        let shot = f.shot();
        let (content, grid, caption) = (f.ui.get_content_bottom(), f.ui.get_grid_bottom(), f.ui.get_caption_bottom());
        assert!(grid <= content, "{name}: tile grid bottom {grid} clipped by content area bottom {content}");
        assert!(caption <= content, "{name}: caption bottom {caption} clipped by content area bottom {content}");
        shot.save_png(&format!("shell-get-started-640x480-{name}"));
    }
}

#[test]
fn screen_segment_restores_last_screen_mode() {
    let f = Fixture::new(1);
    let picked = Rc::new(Cell::new(-1));
    let p = picked.clone();
    f.ui.on_mode_picked(move |m| p.set(m));
    f.ui.set_last_screen_mode(0);
    f.ui.set_record_mode(5);
    f.click(|ui| ui.get_screen_at());
    assert_eq!((f.ui.get_record_mode(), picked.get()), (0, 0));
    f.ui.set_last_screen_mode(2);
    f.ui.set_record_mode(4);
    f.click(|ui| ui.get_screen_at());
    assert_eq!((f.ui.get_record_mode(), picked.get()), (2, 2));
}

#[test]
fn mode_tiles_report_mode_picked() {
    let f = Fixture::new(1);
    let picked = Rc::new(Cell::new(-1));
    let p = picked.clone();
    f.ui.on_mode_picked(move |m| p.set(m));
    f.ui.set_record_mode(5);
    f.ui.set_last_screen_mode(0);
    f.click(|ui| ui.get_tile_at().row_data(1).expect("tile"));
    assert_eq!((f.ui.get_record_mode(), picked.get(), f.ui.get_last_screen_mode()), (1, 1, 1));
}

#[test]
fn game_tile_and_segment_open_games_page() {
    let f = Fixture::new(1);
    let picked = Rc::new(Cell::new(-1));
    let p = picked.clone();
    f.ui.on_mode_picked(move |m| p.set(m));
    f.click(|ui| ui.get_tile_at().row_data(4).expect("tile"));
    assert_eq!((f.ui.get_record_mode(), picked.get()), (4, 4));
    f.ui.set_record_mode(1);
    picked.set(-1);
    f.click(|ui| ui.get_game_at());
    assert_eq!((f.ui.get_record_mode(), picked.get()), (4, 4));
}

#[test]
fn area_tile_sets_mode_and_opens_selector() {
    let f = Fixture::new(1);
    let picked = Rc::new(Cell::new(-1));
    let p = picked.clone();
    f.ui.on_mode_picked(move |m| p.set(m));
    f.click(|ui| ui.get_tile_at().row_data(0).expect("tile"));
    assert_eq!((f.ui.get_record_mode(), picked.get(), f.ui.get_last_screen_mode()), (0, 0, 0));
}

/// A mode the OS cannot do: its tile and toolbar segment ignore clicks and the hover hint is the reason; clearing the
/// reason brings the control back.
#[test]
fn a_mode_with_a_reason_cannot_be_picked() {
    let f = Fixture::new(1);
    let picked = Rc::new(Cell::new(-1));
    let p = picked.clone();
    f.ui.on_mode_picked(move |m| p.set(m));
    f.ui.global::<Caps>().set_device_capture_reason("Camera and HDMI capture is only available on Windows".into());
    f.ui.global::<Caps>().set_game_library_reason("The game library is only available on Windows".into());
    f.click(|ui| ui.get_tile_at().row_data(3).expect("tile"));
    f.click(|ui| ui.get_tile_at().row_data(4).expect("tile"));
    f.click(|ui| ui.get_game_at());
    assert_eq!((f.ui.get_record_mode(), picked.get()), (1, -1), "disabled tiles and segments do nothing");
    f.ui.global::<Caps>().set_device_capture_reason("".into());
    f.click(|ui| ui.get_tile_at().row_data(3).expect("tile"));
    assert_eq!((f.ui.get_record_mode(), picked.get()), (3, 3), "no reason: the tile works again");
}

/// PNGs of the selector window: target/tmp/ui-renders/area-select-<lang>-<scheme>-<w>x<h>.png.
#[test]
fn area_selector_renders() {
    for lang in ["", "fr"] {
        let _ = slint::select_bundled_translation(lang);
        for dark in [false, true] {
            for (w, h) in [(640u32, 480u32), (1280, 720)] {
                install_platform();
                let ui = AreaSelectWindow::new().expect("selector");
                ui.show().expect("show");
                let win = window(w, h);
                ui.set_has_sel(true);
                ui.set_sel_x(80.0);
                ui.set_sel_y(120.0);
                ui.set_sel_w(320.0);
                ui.set_sel_h(180.0);
                ui.set_size_label("1280 × 720".into());
                ui.global::<Palette>().set_color_scheme(if dark { slint::language::ColorScheme::Dark } else { slint::language::ColorScheme::Light });
                let shot = capture(ui.window(), &win, w, h);
                let name = if lang.is_empty() { "en" } else { lang };
                shot.save_png(&format!("area-select-{name}-{}-{w}x{h}", if dark { "dark" } else { "light" }));
            }
        }
    }
    let _ = slint::select_bundled_translation("");
}

/// PNGs of the Area outline and of Home in Area mode with the "Change area" link (640x480, light and dark).
#[test]
fn area_outline_and_home_area_mode_render() {
    for dark in [false, true] {
        let scheme = if dark { slint::language::ColorScheme::Dark } else { slint::language::ColorScheme::Light };
        let d = if dark { "dark" } else { "light" };
        install_platform();
        let o = AreaOutlineWindow::new().expect("outline");
        o.show().expect("show");
        let win = window(640, 480);
        o.global::<Palette>().set_color_scheme(scheme);
        capture(o.window(), &win, 640, 480).save_png(&format!("area-outline-{d}-640x480"));
        let f = Fixture::sized(if dark { 2 } else { 1 }, 640, 480);
        f.ui.set_record_mode(2);
        f.ui.set_summary("Area 1280 × 720 · Display 1".into());
        f.ui.set_area_link_visible(true);
        f.shot().save_png(&format!("home-area-{d}-640x480"));
    }
}

#[test]
fn window_tile_picks_window_mode() {
    let f = Fixture::new(1);
    let picked = Rc::new(Cell::new(-1));
    let p = picked.clone();
    f.ui.on_mode_picked(move |m| p.set(m));
    f.click(|ui| ui.get_tile_at().row_data(2).expect("tile"));
    assert_eq!((f.ui.get_record_mode(), picked.get(), f.ui.get_last_screen_mode()), (2, 2, 2));
}

fn picker_rows() -> slint::ModelRc<PickRow> {
    let long = format!("Quarterly report {}", "very long title ".repeat(30));
    slint::ModelRc::new(slint::VecModel::from(vec![
        PickRow { title: long.into(), exe: "winword.exe".into(), minimized: false },
        PickRow { title: "Tài liệu — 東京".into(), exe: "notepad.exe".into(), minimized: false },
        PickRow { title: "Minimised app".into(), exe: "calc.exe".into(), minimized: true },
    ]))
}

#[test]
fn picker_renders_and_cancels() {
    for (w, h) in [(640, 480), (1280, 720)] {
        for (name, force) in [("light", 1), ("dark", 2)] {
            let f = Fixture::sized(force, w, h);
            let (chosen, cancelled) = (Rc::new(Cell::new(-1)), Rc::new(Cell::new(0)));
            let (c, x) = (chosen.clone(), cancelled.clone());
            f.ui.on_picker_choose(move |i| c.set(i));
            f.ui.on_picker_cancel(move || x.set(x.get() + 1));
            f.ui.set_picker_rows(picker_rows());
            f.ui.set_picker_open(true);
            f.shot().save_png(&format!("window-picker-{w}x{h}-{name}"));
            if force == 2 {
                slint::select_bundled_translation("fr").expect("fr");
                f.shot().save_png(&format!("window-picker-{w}x{h}-{name}-fr"));
                slint::select_bundled_translation("").expect("en");
            }
            f.click(|ui| ui.get_picker_first_row_at());
            assert_eq!(chosen.get(), 0);
            // the elided title shows in full on hover
            let p = f.ui.get_picker_first_row_at();
            hover(&f.win, p.x, p.y + 1.0);
            f.shot();
            assert!(f.ui.global::<NotYetState>().get_text().contains("very long title very long title very long title"));
            assert!(f.ui.global::<NotYetState>().get_visible());
            common::ui::key(&f.win, slint::platform::Key::Escape);
            f.ui.set_picker_open(false); // Rust's close()
            f.shot();
            assert!(!f.ui.global::<NotYetState>().get_visible(), "tooltip cleared with the picker");
            f.ui.set_picker_open(true);
            f.shot();
            assert_eq!(cancelled.get(), 1, "{w}x{h} {name}: Esc cancels");
            f.click(|ui| ui.get_picker_cancel_at());
            assert_eq!(cancelled.get(), 2, "{w}x{h} {name}: Cancel button");
        }
    }
}

#[test]
fn minimised_picker_row_does_not_choose() {
    let f = Fixture::new(1);
    let chosen = Rc::new(Cell::new(-1));
    let c = chosen.clone();
    f.ui.on_picker_choose(move |i| c.set(i));
    f.ui.set_picker_rows(picker_rows());
    f.ui.set_picker_open(true);
    f.click(|ui| { let p = ui.get_picker_first_row_at(); Pt { x: p.x, y: p.y + 88.0 } });
    assert_eq!(chosen.get(), -1);
    assert!(f.ui.get_picker_hint_shown(), "minimised row hover shows the hint");
}

#[test]
fn device_tile_and_hdmi_segment_open_dialog() {
    let f = Fixture::new(1);
    let picked = Rc::new(Cell::new(-1));
    let p = picked.clone();
    f.ui.on_mode_picked(move |m| p.set(m));
    f.click(|ui| ui.get_tile_at().row_data(3).expect("tile"));
    assert_eq!((f.ui.get_record_mode(), picked.get()), (3, 3));
    f.ui.set_record_mode(1);
    picked.set(-1);
    f.click(|ui| ui.get_hdmi_at());
    assert_eq!((f.ui.get_record_mode(), picked.get()), (3, 3));
}

#[test]
fn audio_toggles_locked_in_device_mode() {
    let f = Fixture::new(1);
    let (settings, _) = counter(&f.ui);
    f.ui.set_audio_index(0);
    f.ui.set_record_mode(3);
    f.click(|ui| ui.get_speaker_at());
    f.click(|ui| ui.get_mic_at());
    assert_eq!((f.ui.get_audio_index(), settings.get()), (0, 0));
    f.ui.set_record_mode(1);
    f.click(|ui| ui.get_speaker_at());
    assert_eq!(f.ui.get_audio_index(), 1);
}

#[test]
fn device_dialog_renders() {
    for (w, h) in [(640, 480), (1280, 720)] {
        for scheme in [1, 2] {
            let f = Fixture::sized(scheme, w, h);
            let st = f.ui.global::<DeviceState>();
            let it = |l: &str| SelectItem { value: l.into(), label: l.into() };
            st.set_videos(Rc::new(slint::VecModel::from(vec![it("Cam Link 4K")])).into());
            st.set_formats(Rc::new(slint::VecModel::from(vec![it("1920×1080 · 60 fps · mjpeg")])).into());
            st.set_audios(Rc::new(slint::VecModel::from(vec![it("None"), it("Digital Audio (Cam Link 4K)")])).into());
            st.set_video_index(0);
            st.set_format_index(0);
            st.set_audio_index(1);
            st.set_status("The device is in use by another app".into());
            st.set_open(true);
            let shot = f.shot();
            shot.save_png(&format!("device_dialog_{w}x{h}_{}", if scheme == 1 { "light" } else { "dark" }));
            assert!(shot.mean_luma() > 1.0);
        }
    }
}

/// PNGs of Home in Audio mode while recording (meter bars beside the summary): audio-home-<lang>-<scheme>-<w>x<h>.png.
#[test]
fn audio_mode_meter_renders() {
    for lang in ["", "fr"] {
        let _ = slint::select_bundled_translation(lang);
        for dark in [false, true] {
            for (w, h) in [(640u32, 480u32), (1280, 720)] {
                let f = Fixture::sized(if dark { 2 } else { 1 }, w, h);
                f.ui.set_record_mode(5);
                f.ui.set_recording(true);
                f.ui.set_meter_visible(true);
                f.ui.set_meter_left(0.7);
                f.ui.set_meter_right(0.4);
                f.ui.set_summary("System + Mic · audio only".into());
                f.shot().save_png(&format!("audio-home-{}-{}-{w}x{h}", if lang.is_empty() { "en" } else { lang }, if dark { "dark" } else { "light" }));
            }
        }
    }
    let _ = slint::select_bundled_translation("");
}

#[test]
fn pause_button_enabled_only_while_recording() {
    let f = Fixture::new(1);
    let n = Rc::new(Cell::new(0));
    let n2 = n.clone();
    f.ui.on_toggle_pause(move || n2.set(n2.get() + 1));
    f.click(|ui| ui.get_pause_at());
    assert_eq!(n.get(), 0, "idle: disabled");
    f.ui.set_recording(true);
    f.ui.set_busy(true);
    f.click(|ui| ui.get_pause_at());
    assert_eq!(n.get(), 0, "busy: disabled");
    f.ui.set_busy(false);
    f.click(|ui| ui.get_pause_at());
    assert_eq!(n.get(), 1, "recording: enabled");
    f.ui.set_paused(true);
    f.click(|ui| ui.get_pause_at());
    assert_eq!(n.get(), 2, "paused: Resume enabled");
    for lang in ["en", "fr"] {
    for (name, force) in [("light", 1), ("dark", 2)] {
        for (w, h) in [(640, 480), (1280, 720)] {
            let f = Fixture::sized(force, w, h);
            let _ = slint::select_bundled_translation(if lang == "en" { "" } else { lang });
            f.ui.set_recording(true);
            f.ui.set_paused(true);
            f.ui.set_status("Paused".into());
            let shot = f.shot();
            let p = f.ui.get_pause_at();
            assert!(p.x > 0.0 && p.x < w as f32 && p.y < h as f32, "{name} {w}x{h}: pause button off screen at {},{}", p.x, p.y);
            shot.save_png(&format!("shell-paused-{lang}-{w}x{h}-{name}"));
        }
    }
    }
    let _ = slint::select_bundled_translation("");
}
