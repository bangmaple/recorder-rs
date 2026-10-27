//! Offscreen tests of the Updates card on the General page in the real `ui/app.slint`. The card is driven only through
//! properties and callbacks (the update flow is not wired into the app yet).
mod common;
use common::ui::{capture, click, hover, install_platform, key, window, Shot};
use recorder::update::card::{card_model, CardModel};
use recorder::update::flow::{view, ErrKind, UpdateState as S};
use slint::platform::Key;
use std::cell::Cell;
use std::rc::Rc;

slint::slint! {
    import { Palette } from "std-widgets.slint";
    import { App, Pt } from "../ui/app.slint";
    import { NotYetState } from "../ui/components/not-yet.slint";
    export { App, Pt, Palette, NotYetState }
}

const GENERAL: i32 = 1;
const URL: &str = "https://github.com/o/r/releases/tag/v0.2.0";

struct Fixture {
    ui: App,
    size: (u32, u32),
    win: Rc<slint::platform::software_renderer::MinimalSoftwareWindow>,
    // check, download, install, cancel, later, open-notes, settings-changed
    n: [Rc<Cell<u32>>; 7],
}

impl Fixture {
    fn new(force: i32) -> Fixture {
        Fixture::sized(force, 720, 520)
    }
    fn sized(force: i32, w: u32, h: u32) -> Fixture {
        install_platform();
        let ui = App::new().expect("app");
        ui.show().expect("show");
        let win = window(w, h);
        // 1 = light, 2 = dark; the only place the color scheme is forced
        ui.global::<Palette>().set_color_scheme(if force == 1 { slint::language::ColorScheme::Light } else { slint::language::ColorScheme::Dark });
        ui.set_page(GENERAL);
        let n: [Rc<Cell<u32>>; 7] = std::array::from_fn(|_| Rc::new(Cell::new(0)));
        let c = n.clone();
        ui.on_update_check({ let c = c[0].clone(); move || c.set(c.get() + 1) });
        ui.on_update_download({ let c = c[1].clone(); move || c.set(c.get() + 1) });
        ui.on_update_install({ let c = c[2].clone(); move || c.set(c.get() + 1) });
        ui.on_update_cancel({ let c = c[3].clone(); move || c.set(c.get() + 1) });
        ui.on_update_later({ let c = c[4].clone(); move || c.set(c.get() + 1) });
        ui.on_open_notes({ let c = c[5].clone(); move || c.set(c.get() + 1) });
        ui.on_settings_changed({ let c = c[6].clone(); move || c.set(c.get() + 1) });
        Fixture { ui, size: (w, h), win, n }
    }
    fn shot(&self) -> Shot {
        capture(self.ui.window(), &self.win, self.size.0, self.size.1)
    }
    fn counts(&self) -> [u32; 7] {
        std::array::from_fn(|i| self.n[i].get())
    }
    /// What Rust does with a flow state: push the card model into the window.
    fn show_state(&self, s: &S, busy: Option<&str>) -> CardModel {
        let m = card_model(&view(s, "0.1.0"), busy);
        self.ui.set_update_text(m.text.as_str().into());
        self.ui.set_update_notes(m.notes.as_str().into());
        self.ui.set_update_action(m.action);
        self.ui.set_update_progress(m.progress);
        self.ui.set_update_notes_url(m.notes_url.as_str().into());
        self.ui.set_update_disabled(m.disabled);
        self.ui.set_update_busy(busy.is_some());
        self.ui.set_update_busy_reason(m.tooltip.as_str().into());
        self.shot();
        // the card sits below the Language row and can start below the fold: wheel the page to its end
        self.wheel(-2000.0);
        m
    }
    fn wheel(&self, dy: f32) {
        let p = slint::LogicalPosition::new(self.size.0 as f32 * 0.6, self.size.1 as f32 * 0.6);
        self.win.dispatch_event(slint::platform::WindowEvent::PointerMoved { position: p });
        self.win.dispatch_event(slint::platform::WindowEvent::PointerScrolled { position: p, delta_x: 0.0, delta_y: dy });
        self.win.dispatch_event(slint::platform::WindowEvent::PointerExited);
        self.shot();
    }
    fn click(&self, at: impl Fn(&App) -> Pt) {
        self.shot();
        let p = at(&self.ui);
        click(&self.win, p.x, p.y);
        self.shot();
    }
    fn tip(&self) -> (bool, String) {
        let s = self.ui.global::<NotYetState>();
        (s.get_visible(), s.get_text().to_string())
    }
}

fn avail(notes: &str) -> S {
    S::Available { ver: "0.2.0".into(), notes: notes.into(), size: 1, url: URL.into() }
}
fn ready() -> S {
    S::Ready { ver: "0.2.0".into(), sha: "x".into() }
}
fn downloading(p: u8) -> S {
    S::Downloading { ver: "0.2.0".into(), progress: p }
}

const LONG_NOTES: &str = "Fixes:\n- recording no longer stops when the display sleeps\n- the export dialog remembers its folder\n- \u{202e}txt.exe\u{202c} looks odd on purpose\nAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

/// Every state the card can show, with the busy reason where it applies (name, state, busy).
fn all_states() -> Vec<(&'static str, S, Option<&'static str>)> {
    vec![
        ("disabled", S::Disabled, None),
        ("idle", S::Idle, None),
        ("checking", S::Checking, None),
        ("up-to-date", S::UpToDate, None),
        ("available", avail(LONG_NOTES), None),
        ("downloading-40", downloading(40), None),
        ("ready", ready(), None),
        ("install-busy", ready(), Some("Finish recording, export and agent jobs first")),
        ("installing", S::Installing, None),
        ("restart-required", S::RestartRequired, None),
        ("error", S::Error { message: "Update failed verification and was deleted".into(), kind: ErrKind::Verify }, None),
        ("busy-refused", S::Error { message: "Finish recording, export and agent jobs first".into(), kind: ErrKind::Busy("recording") }, Some("recording")),
    ]
}

#[test]
fn disabled_shows_exact_text_and_no_button() {
    for force in [1, 2] {
        let f = Fixture::new(force);
        f.show_state(&S::Disabled, None);
        assert_eq!(f.ui.get_update_text(), "Updates: no update source configured");
        assert!(!f.ui.get_update_button_visible());
        // where a button would be, and where the switch would be: nothing fires
        f.click(|ui| ui.get_update_button_at());
        f.click(|ui| ui.get_update_check_auto_at());
        f.click(|ui| ui.get_update_notes_link_at());
        assert_eq!(f.counts(), [0; 7], "force {force}");
        // Enter and Space go nowhere either
        for _ in 0..8 {
            key(&f.win, "\t");
            key(&f.win, "\n");
            key(&f.win, " ");
        }
        f.shot();
        // (other page controls may take the keys: only the update callbacks are pinned)
        assert_eq!(f.counts()[..6], [0; 6]);
        assert!(!f.ui.get_update_check_auto_focused() && !f.ui.get_update_button_focused());
    }
}

#[test]
fn each_action_shows_its_button() {
    for (state, text, slot) in [(S::Idle, "Check for updates", 0), (avail(""), "Download", 1), (ready(), "Install and restart", 2)] {
        let f = Fixture::new(1);
        f.show_state(&state, None);
        assert!(f.ui.get_update_button_visible());
        assert_eq!(f.ui.get_update_button_text(), text);
        f.click(|ui| ui.get_update_button_at());
        let mut want = [0; 7];
        want[slot] = 1;
        assert_eq!(f.counts(), want, "{text}");
    }
    // the states without a button show none
    for s in [S::Checking, downloading(10), S::Installing, S::RestartRequired] {
        let f = Fixture::new(1);
        f.show_state(&s, None);
        assert!(!f.ui.get_update_button_visible(), "{s:?}");
        f.click(|ui| ui.get_update_button_at());
        assert_eq!(f.counts()[..3], [0, 0, 0], "{s:?}");
    }
}

#[test]
fn install_disabled_while_busy() {
    let f = Fixture::new(1);
    f.show_state(&ready(), Some("Finish recording, export and agent jobs first"));
    assert!(!f.ui.get_update_button_enabled());
    f.click(|ui| ui.get_update_button_at());
    assert_eq!(f.counts()[2], 0, "a click on a busy Install fired");
    // tooltip says why
    let p = f.ui.get_update_button_at();
    hover(&f.win, p.x, p.y);
    f.shot();
    assert_eq!(f.tip(), (true, "Finish recording, export and agent jobs first".to_string()));
    // not busy: enabled, fires once, no tooltip
    f.show_state(&ready(), None);
    assert!(f.ui.get_update_button_enabled());
    hover(&f.win, 1.0, 1.0);
    f.shot();
    f.click(|ui| ui.get_update_button_at());
    assert_eq!(f.counts()[2], 1);
    hover(&f.win, p.x, p.y);
    f.shot();
    assert!(!f.tip().0, "idle Install shows a tooltip");
    // busy only blocks Install: Download and Check stay live
    f.show_state(&avail(""), Some("busy"));
    assert!(f.ui.get_update_button_enabled());
    f.click(|ui| ui.get_update_button_at());
    assert_eq!(f.counts()[1], 1);
}

#[test]
fn enter_and_space_on_a_busy_install_do_nothing() {
    let f = Fixture::new(1);
    f.show_state(&ready(), Some("busy"));
    for _ in 0..10 {
        key(&f.win, "\t");
        f.shot();
        assert!(!f.ui.get_update_button_focused(), "Tab focused a disabled Install");
        key(&f.win, "\n");
        key(&f.win, " ");
    }
    assert_eq!(f.counts()[2], 0);
    // a click while it was enabled put focus on it; the lock arrives; Enter must still not install
    let f = Fixture::new(1);
    f.show_state(&ready(), None);
    f.click(|ui| ui.get_update_button_at());
    assert_eq!(f.counts()[2], 1);
    f.show_state(&ready(), Some("busy"));
    key(&f.win, "\n");
    key(&f.win, " ");
    f.shot();
    assert_eq!(f.counts()[2], 1, "Enter installed while busy");
}

#[test]
fn tab_reaches_the_button_and_enter_fires_it() {
    for (state, slot) in [(S::Idle, 0), (avail(""), 1), (ready(), 2)] {
        let f = Fixture::new(1);
        f.show_state(&state, None);
        let mut reached = false;
        for _ in 0..30 {
            key(&f.win, "\t");
            f.shot();
            if f.ui.get_update_button_focused() {
                reached = true;
                break;
            }
        }
        assert!(reached, "Tab never reached the update button ({state:?})");
        key(&f.win, "\n");
        f.shot();
        let mut want = [0; 7];
        want[slot] = 1;
        assert_eq!(f.counts(), want);
    }
}

#[test]
fn secondary_buttons_fire_their_callbacks() {
    let f = Fixture::new(1);
    f.show_state(&avail("notes"), None);
    f.click(|ui| ui.get_update_later_at());
    f.click(|ui| ui.get_update_notes_link_at());
    assert_eq!(f.counts(), [0, 0, 0, 0, 1, 1, 0]);
    f.show_state(&downloading(40), None);
    f.click(|ui| ui.get_update_cancel_at());
    assert_eq!(f.counts(), [0, 0, 0, 1, 1, 1, 0]);
    // no Later outside Available, no Cancel outside a download, no link without a URL
    f.show_state(&S::Idle, None);
    let before = f.counts();
    f.click(|ui| ui.get_update_later_at());
    f.click(|ui| ui.get_update_cancel_at());
    f.click(|ui| ui.get_update_notes_link_at());
    assert_eq!(f.counts(), before);
}

#[test]
fn progress_bar_visible_only_when_downloading() {
    let f = Fixture::new(1);
    for (name, s, busy) in all_states() {
        f.show_state(&s, busy);
        assert_eq!(f.ui.get_update_progress_visible(), name == "downloading-40", "{name}");
        assert_eq!(f.ui.get_update_track_visible(), name == "downloading-40", "{name}: the bar itself");
    }
    f.show_state(&downloading(40), None);
    assert!((f.ui.get_update_progress_fill() - 0.4).abs() < 0.01, "fill {}", f.ui.get_update_progress_fill());
    f.show_state(&downloading(0), None);
    assert!(f.ui.get_update_progress_visible() && f.ui.get_update_progress_fill() < 0.01);
    f.show_state(&downloading(100), None);
    assert!((f.ui.get_update_progress_fill() - 1.0).abs() < 0.01);
}

#[test]
fn auto_check_toggle_emits_once_and_locks() {
    let f = Fixture::new(1);
    f.show_state(&S::Idle, None);
    assert!(f.ui.get_auto_check_updates(), "default is on");
    f.click(|ui| ui.get_update_check_auto_at());
    assert_eq!((f.counts()[6], f.ui.get_auto_check_updates()), (1, false), "one click, one settings-changed");
    f.click(|ui| ui.get_update_check_auto_at());
    assert_eq!((f.counts()[6], f.ui.get_auto_check_updates()), (2, true));
    // pushed from Rust: no echo, however often and whatever the page does
    for v in [false, true, false, true] {
        f.ui.set_auto_check_updates(v);
        f.shot();
    }
    for (_, s, busy) in all_states() {
        f.show_state(&s, busy);
    }
    assert_eq!(f.counts()[6], 2, "a value pushed from Rust called settings-changed");
    // locked while recording or while a start/stop is in flight: pointer and keyboard do nothing
    for (recording, busy) in [(true, false), (false, true)] {
        f.ui.set_recording(recording);
        f.ui.set_busy(busy);
        f.shot();
        assert!(!f.ui.get_update_check_auto_enabled());
        let before = (f.counts()[6], f.ui.get_auto_check_updates());
        f.click(|ui| ui.get_update_check_auto_at());
        for _ in 0..30 {
            key(&f.win, "\t");
            key(&f.win, " ");
            key(&f.win, "\n");
        }
        f.shot();
        assert_eq!((f.counts()[6], f.ui.get_auto_check_updates()), before, "recording {recording} busy {busy}");
        // Tab can focus the Language row (never locked), which scrolls the page up: bring the card back
        f.wheel(-2000.0);
        let p = f.ui.get_update_check_auto_at();
        hover(&f.win, p.x, p.y);
        f.shot();
        assert_eq!(f.tip(), (true, if recording { "Locked while recording" } else { "Locked while working" }.to_string()));
        hover(&f.win, 1.0, 1.0);
    }
    f.ui.set_busy(false);
    f.shot();
    f.click(|ui| ui.get_update_check_auto_at());
    assert_eq!(f.counts()[6], 3, "unlocked again");
}

#[test]
fn keyboard_toggle_of_the_switch_emits_once_and_a_lock_that_arrives_while_focused_stops_it() {
    let f = Fixture::new(1);
    f.show_state(&S::Idle, None);
    let mut reached = false;
    for _ in 0..30 {
        key(&f.win, "\t");
        f.shot();
        if f.ui.get_update_check_auto_focused() {
            reached = true;
            break;
        }
    }
    assert!(reached, "Tab never reached the switch");
    key(&f.win, " ");
    f.shot();
    assert_eq!((f.counts()[6], f.ui.get_auto_check_updates()), (1, false));
    f.ui.set_recording(true);
    f.shot();
    key(&f.win, " ");
    key(&f.win, "\n");
    f.shot();
    assert_eq!((f.counts()[6], f.ui.get_auto_check_updates()), (1, false), "the focused switch toggled while locked");
}

#[test]
fn locked_while_recording_disables_every_card_control() {
    let f = Fixture::new(1);
    f.ui.set_recording(true);
    for (s, slots) in [(S::Idle, 0), (avail("n"), 1), (ready(), 2)] {
        f.show_state(&s, None);
        assert!(!f.ui.get_update_button_enabled(), "{s:?}");
        f.click(|ui| ui.get_update_button_at());
        f.click(|ui| ui.get_update_later_at());
        let c = f.counts();
        assert_eq!((c[slots], c[4]), (0, 0), "{s:?}");
        let p = f.ui.get_update_button_at();
        hover(&f.win, p.x, p.y);
        f.shot();
        assert_eq!(f.tip(), (true, "Locked while recording".to_string()), "{s:?}");
        hover(&f.win, 1.0, 1.0);
        f.shot();
    }
    // Cancel stays live: stopping a download must work while recording
    f.show_state(&downloading(40), None);
    f.click(|ui| ui.get_update_cancel_at());
    assert_eq!(f.counts()[3], 1);
}

#[test]
fn notes_bidi_and_very_long_lines_stay_inside_the_card() {
    for (force, w, h) in [(1, 720, 520), (2, 640, 480), (1, 640, 480)] {
        let f = Fixture::sized(force, w, h);
        f.show_state(&avail(LONG_NOTES), None);
        let (l, r) = (f.ui.get_update_card_left(), f.ui.get_update_card_right());
        assert!(f.ui.get_update_notes_right() <= r + 0.5, "notes overflow the card: {} > {r}", f.ui.get_update_notes_right());
        assert!(f.ui.get_update_text_right() <= r + 0.5 && l < r);
        assert!(f.ui.get_update_buttons_right() <= r + 0.5);
        assert!(f.ui.get_update_notes_height() <= 80.5, "notes grew past the cap: {}", f.ui.get_update_notes_height());
        assert!(r <= w as f32, "card past the window: {r} > {w}");
    }
}

#[test]
fn locked_keyboard_cannot_reach_later_or_cancel_like_buttons() {
    let f = Fixture::new(1);
    f.ui.set_recording(true);
    f.show_state(&avail("n"), None);
    for _ in 0..30 {
        key(&f.win, "	");
        key(&f.win, "
");
        key(&f.win, " ");
        f.shot();
    }
    assert_eq!(f.counts()[..5], [0; 5], "a locked card fired through the keyboard: {:?}", f.counts());
}

#[test]
fn long_notes_wrap_instead_of_running_off_one_line() {
    let f = Fixture::new(1);
    f.show_state(&avail(&"word ".repeat(60)), None);
    assert!(f.ui.get_update_notes_height() >= 30.0, "notes did not wrap: {}", f.ui.get_update_notes_height());
}

#[test]
fn card_fits_640x480() {
    for force in [1, 2] {
        let f = Fixture::sized(force, 640, 480);
        f.show_state(&avail(LONG_NOTES), None);
        assert!(f.ui.get_page_bottom() <= 480.5, "General page bottom {} > 480", f.ui.get_page_bottom());
        // the last control can be reached by Tab and is then visible
        for _ in 0..30 {
            key(&f.win, "\t");
            f.shot();
            if f.ui.get_update_check_auto_focused() {
                break;
            }
        }
        assert!(f.ui.get_update_check_auto_focused());
        let p = f.ui.get_update_check_auto_at();
        assert!(p.y <= f.ui.get_general_view_bottom() && p.y > 0.0, "switch at {} not inside the view ({})", p.y, f.ui.get_general_view_bottom());
        f.shot().save_png(&format!("update-card-fit-640x480-{}", if force == 1 { "light" } else { "dark" }));
    }
}

#[test]
fn tab_scrolls_the_last_control_into_view_and_a_press_does_not_scroll() {
    // 640x480 with long notes: the switch starts below the fold of the scrolling page
    let f = Fixture::sized(1, 640, 480);
    f.show_state(&avail(LONG_NOTES), None);
    f.wheel(2000.0); // back to the top
    assert!(f.ui.get_update_check_auto_at().y > f.ui.get_general_view_bottom(), "the switch is not below the fold, the test proves nothing");
    let y0 = f.ui.get_general_scroll_y();
    f.click(|ui| ui.get_browse_at());
    f.click(|ui| ui.get_dir_at());
    assert_eq!(f.ui.get_general_scroll_y(), y0, "a pointer press scrolled the page");
    let mut reached = false;
    for _ in 0..30 {
        key(&f.win, "	");
        f.shot();
        if f.ui.get_update_check_auto_focused() {
            reached = true;
            break;
        }
    }
    assert!(reached, "Tab never reached the switch below the fold");
    let p = f.ui.get_update_check_auto_at();
    // the whole switch (20 px tall, `p` is its centre) is inside the view, not just its middle
    assert!(p.y + 10.0 <= f.ui.get_general_view_bottom(), "focused switch at {} is below the view {}", p.y, f.ui.get_general_view_bottom());
    assert!(f.ui.get_general_scroll_y() < y0, "the page did not scroll");
    // and back up with Shift+Tab: the first control is visible again
    for _ in 0..30 {
        key(&f.win, Key::Backtab);
        f.shot();
        if f.ui.get_update_button_focused() {
            break;
        }
    }
    let b = f.ui.get_update_button_at();
    assert!(f.ui.get_update_button_focused() && b.y <= f.ui.get_general_view_bottom());
}

#[test]
fn pushes_from_rust_never_call_any_callback() {
    let f = Fixture::new(1);
    for round in 0..2 {
        for (_, s, busy) in all_states() {
            f.show_state(&s, busy);
        }
        f.ui.set_auto_check_updates(round == 0);
        f.ui.set_update_busy(round == 0);
        f.shot();
    }
    assert_eq!(f.counts(), [0; 7]);
}

#[test]
fn renders_every_state_light_and_dark() {
    for (w, h) in [(720u32, 520u32), (640, 480)] {
        for (force, scheme) in [(1, "light"), (2, "dark")] {
            let f = Fixture::sized(force, w, h);
            let mut seen: Vec<Vec<u8>> = vec![];
            for (name, s, busy) in all_states() {
                f.show_state(&s, busy);
                let shot = f.shot();
                // nothing leaks past the card, whatever the state
                assert!(f.ui.get_update_card_right() <= w as f32, "{name}");
                assert!(f.ui.get_update_buttons_right() <= f.ui.get_update_card_right() + 0.5, "{name} {w}x{h}");
                assert!(f.ui.get_page_bottom() <= h as f32 + 0.5, "{name}");
                shot.save_png(&format!("update-{name}-{scheme}-{w}x{h}"));
                let px = shot.rgba.clone();
                assert!(!seen.contains(&px), "{name} rendered like an earlier state at {w}x{h} {scheme}");
                seen.push(px);
            }
        }
    }
}
