//! Offscreen tests of the settings pages (General, Video, Audio, About) in the real `ui/app.slint`.
mod common;
use common::ui::{capture, click, hover, install_platform, key, window, Shot};
use slint::platform::Key;
use std::cell::Cell;
use std::rc::Rc;

slint::slint! {
    import { Palette } from "std-widgets.slint";
    import { App, Pt } from "../ui/app.slint";
    import { NotYetState } from "../ui/components/not-yet.slint";
    export { App, Pt, Palette, NotYetState }
}

const W: u32 = 720;
const H: u32 = 520;

struct Fixture {
    ui: App,
    size: (u32, u32),
    win: Rc<slint::platform::software_renderer::MinimalSoftwareWindow>,
}

impl Fixture {
    fn new(force: i32, page: i32) -> Fixture {
        Fixture::sized(force, page, W, H)
    }
    fn sized(force: i32, page: i32, w: u32, h: u32) -> Fixture {
        install_platform();
        let ui = App::new().expect("app");
        ui.show().expect("show");
        let win = window(w, h);
        // 1 = light, 2 = dark; the only place the color scheme is forced
        ui.global::<Palette>().set_color_scheme(if force == 1 { slint::language::ColorScheme::Light } else { slint::language::ColorScheme::Dark });
        ui.set_page(page);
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
    /// Opens a Select by click, moves the highlight down `downs` times, commits with Enter.
    fn pick(&self, at: impl Fn(&App) -> Pt, downs: usize) {
        self.click(at);
        for _ in 0..downs {
            key(&self.win, Key::DownArrow);
            self.shot();
        }
        key(&self.win, "\n");
        self.shot();
    }
    fn hover_at(&self, p: Pt) {
        hover(&self.win, p.x, p.y);
        self.shot();
    }
    fn tip(&self) -> (bool, String) {
        let s = self.ui.global::<NotYetState>();
        (s.get_visible(), s.get_text().to_string())
    }
}

fn counter(ui: &App) -> Rc<Cell<u32>> {
    let n = Rc::new(Cell::new(0));
    let c = n.clone();
    ui.on_settings_changed(move || c.set(c.get() + 1));
    n
}

#[test]
fn select_changes_emit_settings_changed_and_index() {
    let f = Fixture::new(1, 2);
    let changed = counter(&f.ui);
    f.pick(|ui| ui.get_engine_at(), 1);
    assert_eq!((f.ui.get_engine_index(), changed.get()), (1, 1));
    f.pick(|ui| ui.get_codec_at(), 1);
    assert_eq!((f.ui.get_codec_index(), changed.get()), (1, 2));
    f.pick(|ui| ui.get_quality_at(), 2);
    assert_eq!((f.ui.get_quality_index(), changed.get()), (2, 3));
    f.pick(|ui| ui.get_fps_at(), 1);
    assert_eq!((f.ui.get_fps_index(), changed.get()), (1, 4));
    // untouched selects keep their value
    assert_eq!(f.ui.get_engine_index(), 1);
}

#[test]
fn programmatic_updates_do_not_echo_settings_changed() {
    let f = Fixture::new(1, 2);
    let changed = counter(&f.ui);
    for page in 1..=3 {
        f.ui.set_page(page);
        f.ui.set_engine_index(1);
        f.ui.set_codec_index(1);
        f.ui.set_quality_index(2);
        f.ui.set_fps_index(1);
        f.ui.set_audio_index(3);
        f.ui.set_out_dir("D:/clips".into());
        f.ui.set_auto_play(true);
        f.shot();
        f.ui.set_engine_index(0);
        f.ui.set_auto_play(false);
        f.shot();
    }
    assert_eq!(changed.get(), 0, "values pushed from Rust must not call settings-changed");
}

#[test]
fn audio_select_matches_toolbar_toggles() {
    let f = Fixture::new(1, 3);
    let changed = counter(&f.ui);
    // Select -> Both (3), then the toolbar speaker flips its bit off: Microphone (2)
    f.pick(|ui| ui.get_source_at(), 3);
    assert_eq!((f.ui.get_audio_index(), changed.get()), (3, 1));
    f.click(|ui| ui.get_speaker_at());
    assert_eq!((f.ui.get_audio_index(), changed.get()), (2, 2));
    // toolbar mic off -> None (0); the Select follows: one Down is "System sound" (1)
    f.click(|ui| ui.get_mic_at());
    assert_eq!(f.ui.get_audio_index(), 0);
    f.pick(|ui| ui.get_source_at(), 1);
    assert_eq!((f.ui.get_audio_index(), changed.get()), (1, 4));
    // toolbar mic on -> Both (3); Down from Both wraps to None, so the Select started from the toolbar value
    f.click(|ui| ui.get_mic_at());
    assert_eq!(f.ui.get_audio_index(), 3);
    f.pick(|ui| ui.get_source_at(), 1);
    assert_eq!(f.ui.get_audio_index(), 0, "Select did not start from the toolbar value");
}

#[test]
fn general_input_switch_and_browse() {
    let f = Fixture::new(1, 1);
    let changed = counter(&f.ui);
    let browsed = Rc::new(Cell::new(0));
    let b = browsed.clone();
    f.ui.on_browse_folder(move || b.set(b.get() + 1));
    f.ui.set_out_dir("D:/clips".into());
    f.click(|ui| ui.get_dir_at());
    for c in ["x", "y", "z", "1", "2"] {
        key(&f.win, c);
    }
    f.shot();
    assert!(f.ui.get_out_dir().ends_with("xyz12"), "typed text did not reach out-dir: {}", f.ui.get_out_dir());
    assert_eq!(changed.get(), 0, "typing alone must not save");
    key(&f.win, "
");
    f.shot();
    assert_eq!(changed.get(), 1, "Enter commits once");
    key(&f.win, "
");
    assert_eq!(changed.get(), 1, "Enter without edits commits nothing");
    // focus loss commits too (Tab moves focus away)
    key(&f.win, "q");
    f.shot();
    assert_eq!(changed.get(), 1);
    key(&f.win, "	");
    f.shot();
    assert_eq!(changed.get(), 2, "focus loss commits once");
    key(&f.win, "	");
    f.shot();
    assert_eq!(changed.get(), 2, "no edits, no commit");
    changed.set(0);
    f.click(|ui| ui.get_auto_play_at());
    assert!(f.ui.get_auto_play());
    assert_eq!(changed.get(), 1);
    f.click(|ui| ui.get_auto_play_at());
    assert!(!f.ui.get_auto_play());
    assert_eq!(changed.get(), 2);
    // Browse is faded until a folder picker exists
    f.click(|ui| ui.get_browse_at());
    assert_eq!(browsed.get(), 0, "faded Browse fired");
    f.hover_at(f.ui.get_browse_at());
    assert_eq!(f.tip(), (true, "Not available yet".to_string()));
}

#[test]
fn settings_disabled_while_recording_or_busy() {
    for (recording, busy, want_tip) in [(true, false, "Locked while recording"), (false, true, "Locked while working")] {
        let f = Fixture::new(1, 1);
        f.ui.set_recording(recording);
        f.ui.set_busy(busy);
        f.ui.set_out_dir("D:/clips".into());
        let changed = counter(&f.ui);

        // General: text field, switch
        f.click(|ui| ui.get_dir_at());
        key(&f.win, "x");
        f.click(|ui| ui.get_auto_play_at());
        assert_eq!((f.ui.get_out_dir().as_str(), f.ui.get_auto_play()), ("D:/clips", false));
        f.hover_at(f.ui.get_dir_at());
        assert_eq!(f.tip(), (true, want_tip.to_string()), "dir tooltip");
        hover(&f.win, 1.0, 1.0);
        f.shot();
        f.hover_at(f.ui.get_auto_play_at());
        assert_eq!(f.tip(), (true, want_tip.to_string()), "switch tooltip");
        hover(&f.win, 1.0, 1.0);

        // Video: every select
        f.ui.set_page(2);
        f.pick(|ui| ui.get_engine_at(), 1);
        f.pick(|ui| ui.get_codec_at(), 1);
        f.pick(|ui| ui.get_quality_at(), 1);
        f.pick(|ui| ui.get_fps_at(), 1);
        assert_eq!((f.ui.get_engine_index(), f.ui.get_codec_index(), f.ui.get_quality_index(), f.ui.get_fps_index()), (0, 0, 0, 0));
        f.hover_at(f.ui.get_engine_at());
        assert_eq!(f.tip(), (true, want_tip.to_string()), "select tooltip");
        hover(&f.win, 1.0, 1.0);

        // Audio
        f.ui.set_page(3);
        f.pick(|ui| ui.get_source_at(), 1);
        assert_eq!(f.ui.get_audio_index(), 0);
        assert_eq!(changed.get(), 0, "a locked control called settings-changed ({want_tip})");

        // idle again: the same select works
        f.ui.set_recording(false);
        f.ui.set_busy(false);
        f.pick(|ui| ui.get_source_at(), 1);
        assert_eq!((f.ui.get_audio_index(), changed.get()), (1, 1));
    }
}

/// y of dropdown row `i` (rows start 44px below the trigger top; the hook sits 18px inside it)
fn row_at(p: Pt, i: usize) -> Pt {
    Pt { x: p.x, y: p.y + 41.0 + 30.0 * i as f32 }
}

#[test]
fn open_select_is_locked_when_recording_starts() {
    let f = Fixture::new(1, 2);
    let changed = counter(&f.ui);
    let closed = Fixture::new(1, 2);
    closed.ui.set_recording(true);
    hover(&closed.win, 1.0, 1.0);
    let baseline = closed.shot();
    for use_enter in [false, true] {
        f.ui.set_recording(false);
        f.ui.set_engine_index(0);
        f.click(|ui| ui.get_engine_at());
        assert_ne!(f.shot().rgba, closed.shot().rgba, "dropdown did not open");
        f.ui.set_recording(true); // F12 pressed while the list is open
        f.shot();
        if use_enter {
            key(&f.win, Key::DownArrow);
            key(&f.win, "
");
        } else {
            let p = row_at(f.ui.get_engine_at(), 1);
            click(&f.win, p.x, p.y);
        }
        hover(&f.win, 1.0, 1.0);
        let shot = f.shot();
        assert_eq!(f.ui.get_engine_index(), 0, "locked select changed (enter: {use_enter})");
        assert_eq!(changed.get(), 0, "locked select emitted settings-changed (enter: {use_enter})");
        assert_eq!(shot.rgba, baseline.rgba, "dropdown still open after the lock (enter: {use_enter})");
    }
}

#[test]
fn picking_the_current_value_emits_nothing() {
    let f = Fixture::new(1, 2);
    let changed = counter(&f.ui);
    f.pick(|ui| ui.get_codec_at(), 0); // Enter on the unchanged highlight
    assert_eq!((f.ui.get_codec_index(), changed.get()), (0, 0));
    f.click(|ui| ui.get_codec_at());
    let p = row_at(f.ui.get_codec_at(), 0); // click on the already selected row
    click(&f.win, p.x, p.y);
    f.shot();
    assert_eq!((f.ui.get_codec_index(), changed.get()), (0, 0));
    f.click(|ui| ui.get_codec_at());
    let p = row_at(f.ui.get_codec_at(), 1);
    click(&f.win, p.x, p.y);
    f.shot();
    assert_eq!((f.ui.get_codec_index(), changed.get()), (1, 1));
}

#[test]
fn pages_snapshot_light_dark() {
    for (name, force) in [("light", 1), ("dark", 2)] {
        let mut lumas = Vec::new();
        for (page, file) in [(1, "general"), (2, "video"), (3, "audio"), (5, "about")] {
            let f = Fixture::new(force, page);
            f.ui.set_summary("Fullscreen · 3840×2160 · 60 fps · HEVC".into());
            f.ui.set_status("Ready — F12 to record".into());
            f.ui.set_out_dir("C:/Users/Administrator/Videos/recorder-rs".into());
            f.ui.set_auto_play(true);
            f.ui.set_audio_index(1);
            f.ui.set_codec_index(0);
            f.ui.set_quality_index(1);
            f.ui.set_fps_index(1);
            f.ui.set_encoder_line("hevc_nvenc (NVIDIA hardware encoder)".into());
            f.ui.set_app_version("0.1.0".into());
            f.ui.set_ffmpeg_version("ffmpeg version 7.1 Copyright (c) 2000-2024 the FFmpeg developers".into());
            let shot = f.shot();
            let first = shot.pixel(0, 0);
            assert!(shot.rgba.chunks_exact(4).any(|p| [p[0], p[1], p[2]] != first), "{file} {name} is blank");
            lumas.push(shot.mean_luma());
            shot.save_png(&format!("page-{file}-{name}"));
        }
        if name == "dark" {
            assert!(lumas.iter().all(|l| *l < 60.0), "dark pages too bright: {lumas:?}");
        } else {
            assert!(lumas.iter().all(|l| *l > 190.0), "light pages too dark: {lumas:?}");
        }
    }
}

#[test]
fn settings_pages_fit_at_minimum_size() {
    for page in [1, 2, 3, 5] {
        let f = Fixture::sized(1, page, 640, 480);
        f.ui.set_recording(true);
        f.ui.set_status("x ".repeat(150).into());
        f.ui.set_ffmpeg_version("ffmpeg version 7.1 Copyright (c) 2000-2024 the FFmpeg developers built with gcc".into());
        f.shot();
        assert!(f.ui.get_page_bottom() <= f.ui.get_content_bottom(), "page {page}: content bottom {} below the area bottom {}", f.ui.get_page_bottom(), f.ui.get_content_bottom());
    }
}
