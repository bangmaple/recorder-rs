//! Offscreen tests of the Meetings settings page and its first-run notice in the real `ui/app.slint`.
mod common;
use common::ui::{capture, click, install_platform, key, window, Shot};
use slint::platform::Key;
use std::cell::Cell;
use std::rc::Rc;

slint::slint! {
    import { Palette } from "std-widgets.slint";
    import { App, Pt } from "../ui/app.slint";
    export { App, Pt, Palette }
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
fn defaults_off_and_rows_disabled_while_off() {
    let f = Fixture::new();
    f.shot();
    assert!(!f.ui.get_meeting_detect());
    assert!(f.ui.get_meeting_audio_only());
    assert!(f.ui.get_meeting_detect_enabled(), "the master switch itself must be usable");
    assert!(!f.ui.get_meeting_rows_enabled(), "per-app rows and audio switch enabled while detection is off");
    // the audio switch is dead while detection is off
    f.click(|ui| ui.get_meeting_audio_at());
    assert!(f.ui.get_meeting_audio_only(), "audio switch toggled while detection was off");
    f.ui.set_meeting_detect(true);
    f.shot();
    assert!(f.ui.get_meeting_rows_enabled());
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
fn locked_while_recording_incl_open_popups_and_keyboard() {
    let f = Fixture::new();
    f.ui.set_meeting_detect(true);
    let changed = counter(&f.ui);
    // a popup open when the recording starts must not accept a pick
    f.click(|ui| ui.get_meeting_teams_at());
    f.ui.set_recording(true);
    f.shot();
    key(&f.win, Key::DownArrow);
    key(&f.win, "\n");
    f.shot();
    assert_eq!((f.ui.get_meeting_teams_index(), changed.get()), (0, 0), "an open popup took a pick while recording");
    // pointer and keyboard on the switches
    f.click(|ui| ui.get_meeting_detect_at());
    f.click(|ui| ui.get_meeting_audio_at());
    for _ in 0..4 {
        key(&f.win, "\t");
        key(&f.win, " ");
        key(&f.win, "\n");
        f.shot();
    }
    assert_eq!((f.ui.get_meeting_detect(), f.ui.get_meeting_audio_only(), changed.get()), (true, true, 0), "a locked switch changed");
    // busy (a start or stop in flight) locks as well
    f.ui.set_recording(false);
    f.ui.set_busy(true);
    f.click(|ui| ui.get_meeting_audio_at());
    assert_eq!((f.ui.get_meeting_audio_only(), changed.get()), (true, 0));
    f.ui.set_busy(false);
    f.click(|ui| ui.get_meeting_audio_at());
    assert_eq!((f.ui.get_meeting_audio_only(), changed.get()), (false, 1), "unlocked again but the switch stayed dead");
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
