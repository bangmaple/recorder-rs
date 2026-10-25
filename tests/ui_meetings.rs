//! Offscreen tests of the Meetings settings page and its first-run notice in the real `ui/app.slint`.
mod common;
use common::ui::{capture, click, draw_now, install_platform, key, window, Shot};
use slint::platform::Key;
use std::cell::Cell;
use std::rc::Rc;

slint::slint! {
    import { Palette } from "std-widgets.slint";
    import { App, Pt, IndicatorWindow } from "../ui/app.slint";
    export { App, Pt, Palette, IndicatorWindow }
}

const MEETINGS: i32 = 6;

struct Fixture {
    ui: App,
    size: (u32, u32),
    win: Rc<slint::platform::software_renderer::MinimalSoftwareWindow>,
}

impl Fixture {
    fn new() -> Fixture {
        Fixture::sized(1, 720, 520)
    }
    fn sized(force: i32, w: u32, h: u32) -> Fixture {
        install_platform();
        let ui = App::new().expect("app");
        ui.show().expect("show");
        let win = window(w, h);
        // 1 = light, 2 = dark; the only place the color scheme is forced
        ui.global::<Palette>().set_color_scheme(if force == 1 { slint::language::ColorScheme::Light } else { slint::language::ColorScheme::Dark });
        ui.set_page(MEETINGS);
        Fixture { ui, size: (w, h), win }
    }
    fn shot(&self) -> Shot {
        capture(self.ui.window(), &self.win, self.size.0, self.size.1)
    }
    fn click(&self, at: impl Fn(&App) -> Pt) {
        self.shot();
        let p = at(&self.ui);
        click(&self.win, p.x, p.y);
        self.shot();
    }
    fn pick(&self, at: impl Fn(&App) -> Pt, downs: usize) {
        self.click(at);
        for _ in 0..downs {
            key(&self.win, Key::DownArrow);
            self.shot();
        }
        key(&self.win, "\n");
        self.shot();
    }
}

fn counter(ui: &App) -> Rc<Cell<u32>> {
    let n = Rc::new(Cell::new(0));
    let c = n.clone();
    ui.on_settings_changed(move || c.set(c.get() + 1));
    n
}

#[test]
fn defaults_off_and_each_row_disabled_while_off() {
    let f = Fixture::new();
    f.shot();
    assert!(!f.ui.get_meeting_detect());
    assert!(f.ui.get_meeting_audio_only());
    assert!(f.ui.get_meeting_detect_enabled(), "the master switch itself must be usable");
    let rows = |ui: &App| [ui.get_meeting_teams_enabled(), ui.get_meeting_zoom_enabled(), ui.get_meeting_meet_enabled(), ui.get_meeting_audio_enabled()];
    assert_eq!(rows(&f.ui), [false; 4], "teams, zoom, meet, audio: each must be off while detection is off");
    // the audio switch is dead while detection is off
    f.click(|ui| ui.get_meeting_audio_at());
    assert!(f.ui.get_meeting_audio_only(), "audio switch toggled while detection was off");
    f.ui.set_meeting_detect(true);
    f.shot();
    assert_eq!(rows(&f.ui), [true; 4]);
}

#[test]
fn master_switch_and_picks_emit_once_each() {
    let f = Fixture::new();
    let changed = counter(&f.ui);
    f.click(|ui| ui.get_meeting_detect_at());
    assert_eq!((f.ui.get_meeting_detect(), changed.get()), (true, 1));
    f.pick(|ui| ui.get_meeting_zoom_at(), 1);
    assert_eq!((f.ui.get_meeting_zoom_index(), changed.get()), (1, 2));
    f.pick(|ui| ui.get_meeting_zoom_at(), 1);
    assert_eq!((f.ui.get_meeting_zoom_index(), changed.get()), (2, 3));
    f.pick(|ui| ui.get_meeting_teams_at(), 1);
    f.pick(|ui| ui.get_meeting_meet_at(), 2);
    assert_eq!((f.ui.get_meeting_teams_index(), f.ui.get_meeting_meet_index(), changed.get()), (1, 2, 5));
    f.click(|ui| ui.get_meeting_audio_at());
    assert_eq!((f.ui.get_meeting_audio_only(), changed.get()), (false, 6));
    // re-picking the current entry is not a change
    f.pick(|ui| ui.get_meeting_zoom_at(), 0);
    assert_eq!(changed.get(), 6, "an unchanged pick emitted");
}

#[test]
fn values_pushed_from_rust_do_not_echo() {
    let f = Fixture::new();
    let changed = counter(&f.ui);
    f.ui.set_meeting_detect(true);
    f.ui.set_meeting_teams_index(2);
    f.ui.set_meeting_zoom_index(1);
    f.ui.set_meeting_meet_index(1);
    f.ui.set_meeting_audio_only(false);
    f.shot();
    f.ui.set_meeting_detect(false);
    f.shot();
    assert_eq!(changed.get(), 0, "a programmatic update emitted settings-changed");
}

#[test]
fn stays_usable_while_recording_or_busy_and_still_emits_once() {
    let f = Fixture::new();
    f.ui.set_meeting_detect(true);
    let changed = counter(&f.ui);
    f.ui.set_recording(true);
    f.shot();
    assert!(f.ui.get_meeting_teams_enabled() && f.ui.get_meeting_zoom_enabled() && f.ui.get_meeting_meet_enabled() && f.ui.get_meeting_audio_enabled() && f.ui.get_meeting_detect_enabled());
    // an auto-started recording must still allow Never for an app, and detection off
    f.pick(|ui| ui.get_meeting_teams_at(), 2);
    assert_eq!((f.ui.get_meeting_teams_index(), changed.get()), (2, 1), "a pick while recording did not take or emitted wrongly");
    f.click(|ui| ui.get_meeting_audio_at());
    assert_eq!((f.ui.get_meeting_audio_only(), changed.get()), (false, 2));
    f.click(|ui| ui.get_meeting_detect_at());
    assert_eq!((f.ui.get_meeting_detect(), changed.get()), (false, 3), "detection could not be turned off while recording");
    f.ui.set_recording(false);
    f.ui.set_busy(true);
    f.click(|ui| ui.get_meeting_detect_at());
    assert_eq!((f.ui.get_meeting_detect(), changed.get()), (true, 4), "busy locked the page");
}

#[test]
fn tab_reaches_the_last_control_and_scrolls_it_into_view() {
    // shorter than the minimum window so the last switch starts below the fold
    let f = Fixture::sized(1, 640, 330);
    f.ui.set_meeting_detect(true);
    f.shot();
    let mut reached = false;
    for _ in 0..10 {
        key(&f.win, "\t");
        f.shot();
        if f.ui.get_meeting_audio_focused() {
            reached = true;
            break;
        }
    }
    assert!(reached, "Tab never reached the audio switch");
    let at = f.ui.get_meeting_audio_at();
    assert!(at.y + 10.0 <= f.ui.get_meeting_view_bottom(), "focused switch at y {} below the view bottom {}", at.y, f.ui.get_meeting_view_bottom());
    assert!(f.ui.get_meeting_scroll_y() < 0.0, "nothing scrolled, so the test did not need to");
}

#[test]
fn notice_has_one_ok_and_blocks_the_page_behind() {
    let f = Fixture::new();
    let oks = Rc::new(Cell::new(0));
    let o = oks.clone();
    f.ui.on_meeting_notice_ok(move || o.set(o.get() + 1));
    let changed = counter(&f.ui);
    f.ui.set_meeting_notice_open(true);
    f.shot();
    assert!(f.ui.get_meeting_notice_focused(), "the single OK must hold the focus");
    // a click on the page behind the dialog reaches nothing
    let p = f.ui.get_meeting_detect_at();
    click(&f.win, p.x, p.y);
    f.shot();
    assert_eq!((f.ui.get_meeting_detect(), changed.get(), oks.get()), (false, 0, 0));
    // Tab does not leave OK; Enter, Escape and a click on OK each answer once
    key(&f.win, "\t");
    f.shot();
    assert!(f.ui.get_meeting_notice_focused());
    key(&f.win, "\n");
    key(&f.win, Key::Escape);
    f.shot();
    assert_eq!(oks.get(), 2);
    f.click(|ui| ui.get_meeting_notice_ok_at());
    assert_eq!(oks.get(), 3);
}

#[test]
fn renders_light_dark_and_640x480() {
    for (name, scheme) in [("light", 1), ("dark", 2)] {
        for (w, h) in [(720, 520), (640, 480)] {
            let f = Fixture::sized(scheme, w, h);
            f.ui.set_meeting_detect(true);
            f.ui.set_meeting_zoom_index(1);
            f.ui.set_meeting_teams_index(2);
            let shot = f.shot();
            let first = shot.pixel(0, 0);
            assert!(shot.rgba.chunks_exact(4).any(|p| [p[0], p[1], p[2]] != first), "{name} {w}x{h} is blank");
            assert!(f.ui.get_page_bottom() <= f.ui.get_content_bottom(), "{name} {w}x{h}: page bottom {} below the area {}", f.ui.get_page_bottom(), f.ui.get_content_bottom());
            shot.save_png(&format!("page-meetings-{name}-{w}x{h}"));
            f.ui.set_meeting_notice_open(true);
            f.shot().save_png(&format!("page-meetings-notice-{name}-{w}x{h}"));
        }
    }
}

fn prompt_counts(ui: &App) -> Rc<Cell<[u32; 3]>> {
    let n = Rc::new(Cell::new([0; 3]));
    let bump = |i: usize| {
        let n = n.clone();
        move || {
            let mut v = n.get();
            v[i] += 1;
            n.set(v);
        }
    };
    ui.on_meeting_record(bump(0));
    ui.on_meeting_not_now(bump(1));
    ui.on_meeting_never(bump(2));
    n
}

fn open_prompt(f: &Fixture) {
    f.ui.set_meeting_prompt_text("Meeting detected (Zoom) — Record?".into());
    f.ui.set_meeting_never_text("Never for Zoom".into());
    f.ui.set_meeting_prompt_open(true);
}

/// Tabs until the prompt card holds the focus (at most 60 presses); returns how many it took.
fn tab_to_prompt(f: &Fixture) -> usize {
    for i in 1..=60 {
        key(&f.win, "	");
        if f.ui.get_meeting_prompt_has_focus() {
            return i;
        }
    }
    panic!("Tab never reached the meeting prompt");
}

#[test]
fn prompt_never_takes_focus_by_itself() {
    let f = Fixture::new();
    let n = prompt_counts(&f.ui);
    f.ui.set_meeting_detect(true);
    f.shot();
    open_prompt(&f);
    f.shot();
    // focus ring is drawn only while the card has focus
    assert!(!f.ui.get_meeting_prompt_has_focus(), "the prompt took the focus on open");
    // keys meant for the app do not answer it
    key(&f.win, "
");
    key(&f.win, " ");
    key(&f.win, Key::Escape);
    assert_eq!(n.get(), [0, 0, 0]);
    assert!(f.ui.get_meeting_prompt_open());
}

#[test]
fn prompt_keyboard_tab_lands_on_not_now_and_ignores_early_enter() {
    let f = Fixture::new();
    let n = prompt_counts(&f.ui);
    f.shot();
    open_prompt(&f);
    draw_now(&f.win, f.size.0, f.size.1);
    tab_to_prompt(&f);
    assert_eq!(f.ui.get_meeting_prompt_focused(), 1, "Tab must land on Not now");
    key(&f.win, "
");
    key(&f.win, " ");
    assert_eq!(n.get(), [0, 0, 0], "Enter/Space within 500 ms of appearing must do nothing");
    f.shot(); // the fake clock moves past 500 ms
    key(&f.win, "
");
    assert_eq!(n.get(), [0, 1, 0]);
    key(&f.win, Key::Escape);
    assert_eq!(n.get(), [0, 2, 0], "Escape = Not now while the card has focus");
    key(&f.win, Key::Backtab);
    assert_eq!(f.ui.get_meeting_prompt_focused(), 0);
    key(&f.win, "
");
    key(&f.win, "	");
    key(&f.win, "	");
    assert_eq!(f.ui.get_meeting_prompt_focused(), 2);
    key(&f.win, " ");
    assert_eq!(n.get(), [1, 2, 1]);
}

#[test]
fn click_on_the_card_focuses_not_now() {
    let f = Fixture::new();
    f.shot();
    open_prompt(&f);
    f.shot();
    let r = f.ui.get_meeting_record_at();
    click(&f.win, r.x, r.y - 40.0); // the title text, not a button
    f.shot();
    assert!(f.ui.get_meeting_prompt_has_focus());
    assert_eq!(f.ui.get_meeting_prompt_focused(), 1);
    // focus leaves on Record, goes to the page, comes back by Tab: on Not now again
    key(&f.win, Key::Backtab);
    assert_eq!(f.ui.get_meeting_prompt_focused(), 0);
    f.click(|ui| ui.get_meeting_detect_at());
    assert!(!f.ui.get_meeting_prompt_has_focus());
    tab_to_prompt(&f);
    assert_eq!(f.ui.get_meeting_prompt_focused(), 1);
}

#[test]
fn prompt_buttons_click_once_and_page_behind_stays_usable() {
    let f = Fixture::new();
    let n = prompt_counts(&f.ui);
    let changed = counter(&f.ui);
    open_prompt(&f);
    f.click(|ui| ui.get_meeting_detect_at());
    assert!(f.ui.get_meeting_detect(), "non-modal: the page behind must take the click");
    assert_eq!(changed.get(), 1);
    f.ui.set_meeting_notice_open(false);
    f.click(|ui| ui.get_meeting_record_at());
    f.click(|ui| ui.get_meeting_not_now_at());
    f.click(|ui| ui.get_meeting_never_at());
    assert_eq!(n.get(), [1, 1, 1]);
}

#[test]
fn prompt_renders_light_dark_and_640x480() {
    for (name, scheme) in [("light", 1), ("dark", 2)] {
        for (w, h) in [(720, 520), (640, 480)] {
            let f = Fixture::sized(scheme, w, h);
            f.ui.set_page(0);
            let before = f.shot();
            open_prompt(&f);
            let shot = f.shot();
            let r = f.ui.get_meeting_record_at();
            let nv = f.ui.get_meeting_never_at();
            assert!(nv.x > 0.0 && r.x < w as f32 && r.y < h as f32, "{name} {w}x{h}: buttons off-window");
            let changed = (0..h).flat_map(|y| (0..w).map(move |x| (x, y))).filter(|&(x, y)| before.pixel(x, y) != shot.pixel(x, y)).count();
            assert!(changed > 2000, "{name} {w}x{h}: prompt not drawn");
            shot.save_png(&format!("meeting-prompt-{name}-{w}x{h}"));
        }
    }
}

#[test]
fn indicator_renders_light_dark_with_red_dot_readable_text_and_stop() {
    use common::ui::luma;
    for (name, scheme) in [("light", slint::language::ColorScheme::Light), ("dark", slint::language::ColorScheme::Dark)] {
        install_platform();
        let ui = IndicatorWindow::new().expect("indicator");
        ui.show().expect("show");
        let win = window(400, 40);
        ui.global::<Palette>().set_color_scheme(scheme);
        ui.set_text("Recording meeting (Google Meet)".into());
        ui.set_elapsed("01:02:05".into());
        let shot = capture(ui.window(), &win, 400, 40);
        shot.save_png(&format!("meeting-indicator-{name}"));
        let reddish = |x0: u32, x1: u32| {
            (x0..x1).flat_map(|x| (0..40).map(move |y| (x, y))).filter(|&(x, y)| {
                let p = shot.pixel(x, y);
                p[0] > 150 && p[1] < 90 && p[2] < 90
            }).count()
        };
        assert!(reddish(8, 28) >= 40, "{name}: no red recording dot ({} red px)", reddish(8, 28));
        assert!(reddish(330, 400) >= 200, "{name}: no red Stop button");
        let spread = |x0: u32, x1: u32| {
            let l: Vec<f64> = (x0..x1).flat_map(|x| (8..32).map(move |y| (x, y))).map(|(x, y)| luma(&shot.pixel(x, y))).collect();
            l.iter().cloned().fold(f64::MIN, f64::max) - l.iter().cloned().fold(f64::MAX, f64::min)
        };
        assert!(spread(30, 250) > 60.0, "{name}: title text has no contrast ({})", spread(30, 250));
        assert!(spread(260, 325) > 40.0, "{name}: elapsed text has no contrast ({})", spread(260, 325));
        ui.hide().expect("hide");
    }
}

const CAPTURE_TEXT: &str = "Google Meet may be blocking screen capture: its window may be black in the recording.";

#[test]
fn capture_banner_is_closed_by_default_and_dismiss_closes_and_collapses_it() {
    let f = Fixture::new();
    f.ui.set_page(0);
    f.shot();
    assert!(!f.ui.get_capture_warning_open());
    assert_eq!(f.ui.get_capture_banner_height(), 0.0);
    f.ui.set_capture_warning_text(CAPTURE_TEXT.into());
    f.ui.set_capture_warning_open(true);
    f.shot();
    assert!(f.ui.get_capture_banner_height() > 20.0);
    f.click(|ui| ui.get_capture_dismiss_at());
    assert!(!f.ui.get_capture_warning_open(), "Dismiss did not close the banner");
    assert_eq!(f.ui.get_capture_banner_height(), 0.0);
}

#[test]
fn capture_banner_renders_light_dark_720x520_and_640x480_without_covering_rec() {
    for (name, scheme) in [("light", 1), ("dark", 2)] {
        for (w, h) in [(720, 520), (640, 480)] {
            let f = Fixture::sized(scheme, w, h);
            f.ui.set_page(0);
            f.ui.set_recording(true);
            let before = f.shot();
            f.ui.set_capture_warning_text(CAPTURE_TEXT.into());
            f.ui.set_capture_warning_open(true);
            let shot = f.shot();
            let bh = f.ui.get_capture_banner_height();
            assert!(bh < 62.0, "{name} {w}x{h}: text needs more than 2 lines ({bh})");
            assert!(f.ui.get_capture_banner_text_bottom() <= f.ui.get_status_row_bottom() + bh + 1.0, "{name} {w}x{h}: text outside its banner");
            let rec = f.ui.get_rec_at();
            assert!(rec.y < f.ui.get_status_row_bottom(), "{name} {w}x{h}: REC is not above the banner");
            let (rx, ry) = (rec.x as i32, rec.y as i32);
            for (dx, dy) in [(0, 0), (10, 0), (0, 10), (-10, 0), (0, -10)] {
                let (x, y) = ((rx + dx) as u32, (ry + dy) as u32);
                assert_eq!(before.pixel(x, y), shot.pixel(x, y), "{name} {w}x{h}: banner changed the REC/Stop control");
            }
            let top = f.ui.get_status_row_bottom() as u32 + 2;
            let band = (top..top + bh as u32 - 4).flat_map(|y| { let shot = &shot; (0..w).map(move |x| common::ui::luma(&shot.pixel(x, y))) }).collect::<Vec<_>>();
            let (lo, hi) = band.iter().fold((255.0f64, 0.0f64), |(a, b), &l| (a.min(l), b.max(l)));
            assert!(hi - lo > 100.0, "{name} {w}x{h}: banner text unreadable (luma {lo:.0}..{hi:.0})");
            assert!(f.ui.get_capture_banner_text_width() <= w as f32, "{name} {w}x{h}: text wider than the window");
            shot.save_png(&format!("capture-banner-{name}-{w}x{h}"));
        }
    }
}

#[test]
fn tab_reaches_the_banner_dismiss_button_and_enter_dismisses_it_only_while_open() {
    let f = Fixture::new();
    f.ui.set_page(0);
    f.shot();
    for _ in 0..80 {
        key(&f.win, "\t");
        assert!(!f.ui.get_capture_dismiss_focused(), "Tab landed on a closed banner");
    }
    let f = Fixture::new();
    f.ui.set_page(0);
    f.ui.set_capture_warning_text(CAPTURE_TEXT.into());
    f.ui.set_capture_warning_open(true);
    f.shot();
    let mut n = 0;
    while !f.ui.get_capture_dismiss_focused() {
        n += 1;
        assert!(n <= 80, "Tab never reached the dismiss button");
        key(&f.win, "\t");
    }
    key(&f.win, "\n");
    assert!(!f.ui.get_capture_warning_open(), "Enter did not dismiss");
}
