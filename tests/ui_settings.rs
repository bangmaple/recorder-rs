//! Offscreen tests of the settings pages (General, Video, Audio, About) in the real `ui/app.slint`.
mod common;
use common::ui::{capture, click, hover, install_platform, key, luma, window, Shot};
use slint::platform::Key;
use slint::Model;
use std::cell::Cell;
use std::rc::Rc;

slint::slint! {
    import { Palette } from "std-widgets.slint";
    import { App, Pt, SelectItem } from "../ui/app.slint";
    import { NotYetState } from "../ui/components/not-yet.slint";
    export { App, Pt, Palette, NotYetState, SelectItem }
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
        f.ui.set_after_record_index(0);
        f.shot();
        f.ui.set_engine_index(0);
        f.ui.set_after_record_index(2);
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
    assert_eq!(f.ui.get_after_record_index(), 0, "default is Open in editor");
    f.pick(|ui| ui.get_after_record_at(), 1);
    assert_eq!((f.ui.get_after_record_index(), changed.get()), (1, 1));
    f.pick(|ui| ui.get_after_record_at(), 1);
    assert_eq!((f.ui.get_after_record_index(), changed.get()), (2, 2));
    // Browse is enabled: a click asks for the folder dialog and shows no tooltip
    f.click(|ui| ui.get_browse_at());
    assert_eq!(browsed.get(), 1, "idle Browse did not fire");
    f.hover_at(f.ui.get_browse_at());
    assert!(!f.tip().0, "idle Browse shows a tooltip");
}

#[test]
fn browse_button_is_enabled_and_locks() {
    for (recording, busy, want_tip) in [(false, false, ""), (true, false, "Locked while recording"), (false, true, "Locked while working")] {
        let f = Fixture::new(1, 1);
        f.ui.set_recording(recording);
        f.ui.set_busy(busy);
        let browsed = Rc::new(Cell::new(0));
        let b = browsed.clone();
        f.ui.on_browse_folder(move || b.set(b.get() + 1));
        f.click(|ui| ui.get_browse_at());
        if want_tip.is_empty() {
            assert_eq!(browsed.get(), 1, "idle Browse did not fire");
            f.hover_at(f.ui.get_browse_at());
            assert!(!f.tip().0, "idle Browse shows a tooltip");
        } else {
            assert_eq!(browsed.get(), 0, "locked Browse fired ({want_tip})");
            f.hover_at(f.ui.get_browse_at());
            assert_eq!(f.tip(), (true, want_tip.to_string()), "locked Browse tooltip");
        }
    }
}

#[test]
fn settings_disabled_while_recording_or_busy() {
    for (recording, busy, want_tip) in [(true, false, "Locked while recording"), (false, true, "Locked while working")] {
        let f = Fixture::new(1, 1);
        f.ui.set_recording(recording);
        f.ui.set_busy(busy);
        f.ui.set_out_dir("D:/clips".into());
        let changed = counter(&f.ui);

        // General: text field, select
        f.click(|ui| ui.get_dir_at());
        key(&f.win, "x");
        f.pick(|ui| ui.get_after_record_at(), 1);
        assert_eq!((f.ui.get_out_dir().as_str(), f.ui.get_after_record_index()), ("D:/clips", 0));
        f.hover_at(f.ui.get_dir_at());
        assert_eq!(f.tip(), (true, want_tip.to_string()), "dir tooltip");
        hover(&f.win, 1.0, 1.0);
        f.shot();
        f.hover_at(f.ui.get_after_record_at());
        assert_eq!(f.tip(), (true, want_tip.to_string()), "after-recording select tooltip");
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
            f.ui.set_after_record_index(0);
            f.ui.set_auto_transcript(true);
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
fn transcript_switch_emits_once_per_flip_never_on_push_and_locks_while_recording() {
    let f = Fixture::new(1, 1);
    let changed = counter(&f.ui);
    f.ui.set_auto_transcript(true);
    f.shot();
    f.ui.set_auto_transcript(false);
    f.shot();
    f.ui.set_auto_transcript(true);
    f.shot();
    assert_eq!(changed.get(), 0, "a value pushed from Rust must not call settings-changed");
    f.click(|ui| ui.get_auto_transcript_at());
    assert_eq!((f.ui.get_auto_transcript(), changed.get()), (false, 1));
    f.click(|ui| ui.get_auto_transcript_at());
    assert_eq!((f.ui.get_auto_transcript(), changed.get()), (true, 2));
    f.ui.set_recording(true);
    f.click(|ui| ui.get_auto_transcript_at());
    assert_eq!((f.ui.get_auto_transcript(), changed.get()), (true, 2), "locked while recording");
    f.hover_at(f.ui.get_auto_transcript_at());
    assert_eq!(f.tip(), (true, "Locked while recording".to_string()));
}

#[test]
fn general_page_with_the_transcript_switch_renders_at_both_sizes() {
    for (name, force) in [("light", 1), ("dark", 2)] {
        let f = Fixture::sized(force, 1, 640, 480);
        f.ui.set_summary("Fullscreen · 3840×2160 · 60 fps · HEVC".into());
        f.ui.set_out_dir("C:/Users/Administrator/Videos/recorder-rs".into());
        f.ui.set_auto_transcript(true);
        f.ui.set_status("x ".repeat(150).into());
        let shot = f.shot();
        assert!(f.ui.get_page_bottom() <= f.ui.get_content_bottom(), "content bottom {} below the area bottom {}", f.ui.get_page_bottom(), f.ui.get_content_bottom());
        shot.save_png(&format!("page-general-transcript-640x480-{name}"));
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

#[test]
fn output_folder_commit_needs_a_difference_and_no_lock() {
    let f = Fixture::new(1, 1);
    let changed = counter(&f.ui);
    f.ui.set_out_dir("D:/clips".into());
    f.click(|ui| ui.get_dir_at());
    // type a, Backspace, Enter: the text is back to what was saved, so nothing is emitted
    key(&f.win, "a");
    key(&f.win, Key::Backspace);
    f.shot();
    assert_eq!(f.ui.get_out_dir().as_str(), "D:/clips");
    key(&f.win, "\n");
    f.shot();
    assert_eq!(changed.get(), 0, "Enter on unchanged text emitted");
    key(&f.win, "\t");
    f.shot();
    assert_eq!(changed.get(), 0, "focus loss on unchanged text emitted");

    // an edit made, then the settings lock (recording starts): losing focus must not save while locked
    f.click(|ui| ui.get_dir_at());
    key(&f.win, "z");
    f.ui.set_recording(true);
    f.shot();
    key(&f.win, "\t");
    f.shot();
    key(&f.win, "\n");
    f.shot();
    // the user goes Home and clicks a tab (focusable): the field loses focus while locked
    f.ui.set_page(0);
    f.click(|ui| ui.get_tab_at().row_data(1).expect("tab"));
    f.ui.set_page(1);
    assert_eq!(changed.get(), 0, "locked field saved settings");
    // unlocked again: the pending edit is saved at once (nobody may have to press Enter), exactly once
    f.ui.set_recording(false);
    f.shot();
    assert_eq!((changed.get(), f.ui.get_out_dir().as_str()), (1, "D:/clipsz"), "edit typed before the lock was not saved when it ended");
    f.click(|ui| ui.get_dir_at());
    key(&f.win, "\n");
    f.shot();
    assert_eq!(changed.get(), 1);
}

#[test]
fn typing_alone_saves_nothing_even_across_a_lock_and_unlock() {
    // typing while unlocked emits only on Enter or focus loss, as before
    let f = Fixture::new(1, 1);
    let changed = counter(&f.ui);
    f.ui.set_out_dir("D:/clips".into());
    f.click(|ui| ui.get_dir_at());
    key(&f.win, "q");
    f.shot();
    assert_eq!(changed.get(), 0, "typing alone saved");
    // locked and unlocked again while the field still has focus: no save until focus is lost or Enter
    f.ui.set_recording(true);
    f.shot();
    f.ui.set_recording(false);
    f.shot();
    assert_eq!(changed.get(), 0, "unlock saved while the field is still being edited");
    key(&f.win, "\n");
    f.shot();
    assert_eq!(changed.get(), 1);
    // an unlock with nothing pending saves nothing
    f.ui.set_recording(true);
    f.shot();
    f.ui.set_recording(false);
    f.shot();
    assert_eq!(changed.get(), 1, "unlock without an edit emitted");
}

/// A path of exactly 120 characters ending in `tail`.
fn long_path(tail: &str) -> String {
    let head = r"C:\Users\Administrator\Videos\recorder-rs\".to_string();
    let fill = 120 - head.len() - tail.len();
    format!("{head}{}{tail}", "d".repeat(fill))
}

#[test]
fn long_output_folder_shows_its_end_and_the_full_path_in_the_tooltip() {
    for (force, name) in [(1, "light"), (2, "dark")] {
        let (a, b) = (long_path(r"\Videos"), long_path(r"\Zzzzzz"));
        assert_eq!((a.len(), b.len()), (120, 120));
        let render = |path: &str| {
            let f = Fixture::new(force, 1);
            f.ui.set_out_dir(path.into());
            let s = f.shot();
            (f, s)
        };
        let (fa, sa) = render(&a);
        let (_fb, sb) = render(&b);
        let (left, right) = (fa.ui.get_dir_left() as u32, fa.ui.get_dir_right() as u32);
        let mid = fa.ui.get_dir_at().y as u32;
        let band = mid - 12..mid + 12;
        // 1. nothing is painted in the field's right padding (text stops at the 12 px inset) or in the gap after it
        sa.save_png(&format!("page-general-long-{name}"));
        let (_fe, empty) = render("");
        for y in band.clone() {
            for x in right - 11..right + 8 {
                assert_eq!(sa.pixel(x, y), empty.pixel(x, y), "{name}: ink in the right padding or gap at ({x},{y})");
            }
        }
        // 2. the END of the path is visible: two paths that differ only in the last characters render differently
        //    in the right part of the field (a clipped start would look the same)
        let tail_x = left + (right - left) * 3 / 5..right - 12;
        let differs = band.clone().any(|y| tail_x.clone().any(|x| sa.pixel(x, y) != sb.pixel(x, y)));
        assert!(differs, "{name}: the end of a long path is not visible in the unfocused field");
        // 3. the start is still there, too: the paths share it, so the left part is identical and has ink
        let head_x = left + 14..left + (right - left) / 3;
        assert!(band.clone().all(|y| head_x.clone().all(|x| sa.pixel(x, y) == sb.pixel(x, y))), "{name}: head differs");
        assert!(band.clone().any(|y| head_x.clone().any(|x| sa.pixel(x, y) != sa.pixel(left + 6, mid - 15))), "{name}: no head text drawn");
        // 4. hover shows the complete path
        let p = fa.ui.get_dir_at();
        fa.hover_at(p);
        assert_eq!(fa.tip(), (true, a.clone()), "{name}: tooltip");
        hover(&fa.win, 1.0, 1.0);
        fa.shot();

        // 5. a click focuses the real field (the overlay goes away) and typing edits the full text
        let before = fa.ui.get_out_dir().to_string();
        fa.click(|ui| ui.get_dir_at());
        assert!(!fa.tip().0, "{name}: tooltip stuck after the click");
        key(&fa.win, "q");
        fa.shot();
        let after = fa.ui.get_out_dir().to_string();
        assert!(after.len() == before.len() + 1 && after.contains('q'), "{name}: click did not focus the field: {after}");
        assert_ne!(fa.shot().rgba, sa.rgba, "{name}: focused field looks like the unfocused one");

        // 6. a short path is shown as is: no tooltip
        let short = Fixture::new(force, 1);
        short.ui.set_out_dir("C:/Users/Administrator/Videos".into());
        short.hover_at(short.ui.get_dir_at());
        assert_eq!(short.tip().0, false, "{name}: short path got a tooltip");
    }
}

#[test]
fn click_toggle_maps_to_clicks_and_locks_while_recording() {
    let f = Fixture::new(1, 0);
    let changed = counter(&f.ui);
    f.ui.set_clicks(true);
    f.shot();
    assert_eq!(changed.get(), 0, "a pushed value does not echo");
    f.click(|ui| ui.get_clicks_toggle_at());
    assert_eq!((f.ui.get_clicks(), changed.get()), (false, 1));
    f.click(|ui| ui.get_clicks_toggle_at());
    assert_eq!((f.ui.get_clicks(), changed.get()), (true, 2));
    f.ui.set_recording(true);
    f.click(|ui| ui.get_clicks_toggle_at());
    assert_eq!((f.ui.get_clicks(), changed.get()), (true, 2), "locked while recording");
    f.hover_at(f.ui.get_clicks_toggle_at());
    assert_eq!(f.tip(), (true, "Locked while recording".to_string()));
}

#[test]
fn video_page_scrolls_and_tab_reveals_mouse_section() {
    let f = Fixture::sized(1, 2, 640, 480);
    f.ui.set_clicks(true);
    f.shot();
    let mut reached = false;
    for _ in 0..30 {
        key(&f.win, "\t");
        f.shot();
        if f.ui.get_click_highlight_focused() {
            reached = true;
            break;
        }
    }
    assert!(reached, "Tab never reached the highlight switch");
    assert!(f.ui.get_video_scroll_y() < 0.0, "scrolled: {}", f.ui.get_video_scroll_y());
}

#[test]
fn video_page_with_the_mouse_section_renders() {
    for (name, force) in [("light", 1), ("dark", 2)] {
        for (w, h) in [(640, 480), (1280, 720)] {
            let f = Fixture::sized(force, 2, w, h);
            f.ui.set_clicks(true);
            f.shot();
            assert!(f.ui.get_page_bottom() <= f.ui.get_content_bottom());
            f.shot().save_png(&format!("page-video-mouse-{w}x{h}-{name}"));
        }
    }
    slint::select_bundled_translation("fr").unwrap();
    let f = Fixture::sized(2, 2, 640, 480);
    f.shot().save_png("page-video-mouse-640x480-dark-fr");
    slint::select_bundled_translation("").unwrap();
}

#[test]
fn encoder_row_on_video_page_locks_while_recording() {
    let f = Fixture::new(1, 2);
    let changed = counter(&f.ui);
    f.pick(|ui| ui.get_encoder_at(), 3);
    assert_eq!((f.ui.get_encoder_index(), changed.get()), (3, 1));
    f.ui.set_encoder_index(0);
    f.shot();
    assert_eq!(changed.get(), 1, "a pushed value must not echo");
    f.ui.set_recording(true);
    f.pick(|ui| ui.get_encoder_at(), 1);
    assert_eq!((f.ui.get_encoder_index(), changed.get()), (0, 1), "locked while recording");
}

fn model_items(ui: &App) {
    let rows: Vec<SelectItem> = ["tiny.en · Fast · 74 MiB", "base.en · Balanced · 141 MiB", "base · Fast · 141 MiB", "small · Balanced · 465 MiB", "large-v3-turbo-q5_0 · Accurate · 547 MiB"]
        .iter()
        .map(|l| SelectItem { value: (*l).into(), label: (*l).into() })
        .collect();
    ui.set_transcript_model_items(std::rc::Rc::new(slint::VecModel::from(rows)).into());
}

fn downloads(ui: &App) -> Rc<Cell<u32>> {
    let n = Rc::new(Cell::new(0));
    let c = n.clone();
    ui.on_download_transcript_model(move |_| c.set(c.get() + 1));
    n
}

#[test]
fn model_section_under_auto_transcript_shows_size_and_state() {
    for (name, force) in [("light", 1), ("dark", 2)] {
        for (w, h) in [(640, 480), (1280, 720)] {
            let f = Fixture::sized(force, 1, w, h);
            model_items(&f.ui);
            f.ui.set_transcript_model_index(3);
            f.ui.set_transcript_status("Ready (465 MiB)".into());
            f.ui.set_transcript_state(2);
            let shot = f.shot();
            assert!(f.ui.get_tm_download_at().y > f.ui.get_auto_transcript_at().y, "the section sits under the switch");
            assert!(!f.ui.get_tm_download_enabled(), "ready: nothing to download");
            shot.save_png(&format!("page-general-transcript-model-{w}x{h}-{name}"));
        }
    }
}

#[test]
fn model_status_line_is_drawn() {
    let f = Fixture::sized(1, 1, 1280, 1000);
    model_items(&f.ui);
    f.ui.set_transcript_model_index(3);
    f.ui.set_transcript_state(2);
    f.ui.set_transcript_status("".into());
    let blank = f.shot().rgba;
    f.ui.set_transcript_status("Ready (465 MiB)".into());
    assert!(blank != f.shot().rgba, "the size/state line is drawn");
}

#[test]
fn model_section_renders_in_french() {
    for (name, force) in [("light", 1), ("dark", 2)] {
        for (w, h) in [(640, 480), (1280, 720)] {
            let f = Fixture::sized(force, 1, w, h);
            slint::select_bundled_translation("fr").unwrap(); // only valid once an App exists
            model_items(&f.ui);
            f.ui.set_transcript_model_index(4);
            f.ui.set_transcript_status("Downloading\u{2026} 42 % \u{b7} not verified yet".into());
            f.ui.set_transcript_state(1);
            f.shot().save_png(&format!("page-general-transcript-model-{w}x{h}-{name}-fr"));
        }
    }
    slint::select_bundled_translation("").unwrap();
}

#[test]
fn webcam_toggle_maps_and_locks_without_camera_or_while_recording() {
    let f = Fixture::new(1, 0);
    let changed = counter(&f.ui);
    f.click(|ui| ui.get_webcam_toggle_at());
    assert_eq!((f.ui.get_webcam(), changed.get()), (true, 1));
    f.ui.set_recording(true);
    f.click(|ui| ui.get_webcam_toggle_at());
    assert_eq!((f.ui.get_webcam(), changed.get()), (true, 1), "locked while recording");
    f.ui.set_recording(false);
    f.ui.set_camera_present(false);
    f.click(|ui| ui.get_webcam_toggle_at());
    assert_eq!((f.ui.get_webcam(), changed.get()), (true, 1), "no camera: disabled");
    f.hover_at(f.ui.get_webcam_toggle_at());
    assert_eq!(f.tip(), (true, "No camera found".to_string()));
}

#[test]
fn video_page_tab_reveals_webcam_section() {
    let f = Fixture::sized(1, 2, 640, 480);
    f.shot();
    let mut reached = false;
    for _ in 0..40 {
        key(&f.win, "	");
        f.shot();
        if f.ui.get_webcam_preview_focused() {
            reached = true;
            break;
        }
    }
    assert!(reached, "Tab never reached the webcam preview button");
    assert!(f.ui.get_video_scroll_y() < 0.0, "scrolled: {}", f.ui.get_video_scroll_y());
}

/// Tabs to the webcam Preview button so the section is scrolled into view (a no-op scroll when it already shows).
fn tab_to_webcam(f: &Fixture) {
    f.shot();
    for _ in 0..40 {
        if f.ui.get_webcam_preview_focused() {
            return;
        }
        key(&f.win, "	");
        f.shot();
    }
    panic!("Tab never reached the webcam preview button");
}

#[test]
fn video_page_with_the_webcam_section_renders() {
    for (lang, langs) in [("", ""), ("fr", "-fr")] {
        if !lang.is_empty() {
            slint::select_bundled_translation(lang).unwrap(); // "" before any App exists errs NoTranslationsBundled
        }
        for (name, force) in [("light", 1), ("dark", 2)] {
            for (w, h) in [(640, 480), (1280, 720)] {
                let f = Fixture::sized(force, 2, w, h);
                f.ui.set_webcam(true);
                tab_to_webcam(&f);
                assert!(f.ui.get_page_bottom() <= f.ui.get_content_bottom());
                f.shot().save_png(&format!("page-video-webcam-{w}x{h}-{name}{langs}"));
            }
        }
    }
    slint::select_bundled_translation("").unwrap();
}

#[test]
fn download_only_on_click() {
    let f = Fixture::sized(1, 1, 1280, 1000);
    let n = downloads(&f.ui);
    model_items(&f.ui);
    f.ui.set_transcript_model_index(2);
    f.shot();
    assert_eq!(n.get(), 0, "loading and opening the page download nothing");
    f.click(|ui| ui.get_tm_download_at());
    assert_eq!(n.get(), 1);
}

#[test]
fn delete_model_removes_file_and_state() {
    let f = Fixture::sized(1, 1, 1280, 1000);
    let got = Rc::new(Cell::new(-1));
    let g = got.clone();
    f.ui.on_delete_transcript_model(move |i| g.set(i));
    model_items(&f.ui);
    f.ui.set_transcript_model_index(4);
    f.click(|ui| ui.get_tm_delete_at());
    assert_eq!(got.get(), -1, "nothing on disk: Delete is disabled");
    f.ui.set_transcript_state(2);
    f.click(|ui| ui.get_tm_delete_at());
    assert_eq!(got.get(), 4);
}

#[test]
fn model_row_greyed_without_whisper() {
    let f = Fixture::sized(1, 1, 1280, 1000);
    let n = downloads(&f.ui);
    model_items(&f.ui);
    f.ui.set_transcript_model_lock("This ffmpeg build has no whisper filter (needs ffmpeg 8.0 or newer built with whisper)".into());
    f.shot();
    assert!(!f.ui.get_tm_download_enabled() && !f.ui.get_tm_model_enabled() && !f.ui.get_tm_language_enabled());
    f.click(|ui| ui.get_tm_download_at());
    assert_eq!(n.get(), 0);
    f.ui.set_transcript_model_lock("".into());
    f.ui.set_transcript_language_lock("English-only model; pick a multilingual model".into());
    f.shot();
    assert!(f.ui.get_tm_download_enabled() && !f.ui.get_tm_language_enabled());
}

#[test]
fn text_counter_counts_clusters_and_never_goes_negative() {
    let f = Fixture::sized(1, 2, 1280, 720);
    f.ui.set_text_overlay(true);
    f.ui.set_overlay_text("\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}e\u{301}".into());
    f.shot();
    assert_eq!(f.ui.get_overlay_chars_left(), 118, "one family emoji and one decomposed e are one each, as in the cap");
    f.ui.set_overlay_text("x".repeat(130).as_str().into());
    f.shot();
    assert_eq!(f.ui.get_overlay_chars_left(), 0, "over the cap: clamped, the text is cut on commit");
}

#[test]
fn text_counter_shows_chars_left() {
    let f = Fixture::sized(1, 2, 1280, 720);
    f.ui.set_text_overlay(true);
    f.shot();
    assert_eq!(f.ui.get_overlay_chars_left(), 120);
    // the field sits below the fold at 1280x720 (webcam/encoder rows above it): Tab-scroll it into view before clicking
    for _ in 0..40 {
        let y = f.ui.get_overlay_text_at().y;
        if y > 0.0 && y < f.size.1 as f32 - 90.0 { break; }
        key(&f.win, "\t");
        f.shot();
    }
    f.click(|ui| ui.get_overlay_text_at());
    for c in "0123456789".chars() {
        key(&f.win, c.to_string());
    }
    f.shot();
    assert_eq!((f.ui.get_overlay_text().as_str(), f.ui.get_overlay_chars_left()), ("0123456789", 110));
    f.shot().save_png("page-video-text-1280x720-light");
    // the section must really be on screen: scroll it into view with Tab, then its field area has ink (text, border)
    let on_screen = |f: &Fixture, name: &str| {
        for _ in 0..40 {
            let y = f.ui.get_overlay_text_at().y;
            if y > 0.0 && y < f.size.1 as f32 - 90.0 {
                break;
            }
            key(&f.win, "\t");
            f.shot();
        }
        let shot = f.shot();
        let p = f.ui.get_overlay_text_at();
        assert!(p.y > 0.0 && p.y < f.size.1 as f32 - 90.0, "{name}: field not scrolled into view ({})", p.y);
        shot.save_png(name);
        let y = p.y as u32;
        let lumas: Vec<f64> = (0..shot.width).map(|x| luma(&shot.pixel(x, y))).collect();
        let (lo, hi) = lumas.iter().fold((255.0f64, 0.0f64), |(l, h), v| (l.min(*v), h.max(*v)));
        assert!(hi - lo > 20.0, "{name}: blank row at the field ({lo}..{hi})");
    };
    let d = Fixture::sized(2, 2, 1280, 720);
    d.ui.set_text_overlay(true);
    d.ui.set_overlay_text("Live · Xin chào · 你好 · مرحبا".into());
    on_screen(&d, "page-video-text-1280x720-dark");
    let small = Fixture::sized(1, 2, 640, 480);
    small.ui.set_text_overlay(true);
    small.ui.set_overlay_text("Live".into());
    on_screen(&small, "page-video-text-640x480-light");
    slint::select_bundled_translation("fr").unwrap();
    let fr = Fixture::sized(2, 2, 640, 480);
    fr.ui.set_text_overlay(true);
    on_screen(&fr, "page-video-text-640x480-dark-fr");
    slint::select_bundled_translation("").unwrap();
}
