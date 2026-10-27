//! Offscreen tests of the Agents page and the agent consent dialog in the real `ui/app.slint`.
mod common;
use common::ui::{advance, capture, click, install_platform, key, settle, window, Shot};
use slint::platform::Key;
use slint::{ModelRc, SharedString, VecModel};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

slint::slint! {
    import { Palette } from "std-widgets.slint";
    import { App, Pt } from "../ui/app.slint";
    export { App, Pt, Palette }
}

const AGENTS: i32 = 7;

struct Fixture {
    ui: App,
    size: (u32, u32),
    win: Rc<slint::platform::software_renderer::MinimalSoftwareWindow>,
}

impl Fixture {
    fn new(page: i32) -> Fixture {
        Fixture::sized(1, page, 720, 520)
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
    /// Lets the clock run first: a timer that fires then (Allow arming) starts an animation, which the capture then finds settled.
    fn shot(&self) -> Shot {
        for _ in 0..3 {
            advance(400);
            self.settle();
        }
        capture(self.ui.window(), &self.win, self.size.0, self.size.1)
    }
    /// Lays out and draws once without moving the fake clock.
    fn settle(&self) {
        settle(&self.win, self.size.0, self.size.1);
    }
    /// Scrolls the page just enough that the point is in view (the page is longer than the window), then clicks it.
    fn click(&self, at: impl Fn(&App) -> Pt) {
        self.shot();
        let mut p = at(&self.ui);
        if self.ui.get_page() == AGENTS {
            let (top, bottom) = (self.ui.get_agents_view_top(), self.ui.get_agents_view_bottom());
            if p.y > bottom - 8.0 {
                self.ui.set_agents_scroll_y(self.ui.get_agents_scroll_y() - (p.y - bottom + 40.0));
                self.shot();
                p = at(&self.ui);
            }
            assert!(p.y > top && p.y < bottom, "the click point {} is outside the view {top}..{bottom}", p.y);
        }
        click(&self.win, p.x, p.y);
        self.shot();
    }
    fn key(&self, k: impl Into<SharedString>) {
        key(&self.win, k);
        self.shot();
    }
    fn lines(&self, lines: &[&str]) {
        let v: Vec<SharedString> = lines.iter().map(|l| SharedString::from(*l)).collect();
        self.ui.set_agent_activity(ModelRc::new(VecModel::from(v)));
    }
    /// What Rust does when it opens the dialog: texts, countdown, Deny focused, not yet armed.
    fn open_consent(&self, title: &str, detail: &str, warning: &str) {
        self.ui.set_consent_armed(false);
        self.ui.set_consent_title(title.into());
        self.ui.set_consent_detail(detail.into());
        self.ui.set_consent_warning(warning.into());
        self.ui.set_consent_seconds_left(60);
        self.ui.set_consent_open(true);
    }
}

#[derive(Default, Clone)]
struct Counts {
    settings: Rc<Cell<u32>>,
    access: Rc<Cell<u32>>,
    regen: Rc<Cell<u32>>,
    copy: Rc<Cell<u32>>,
    clear: Rc<Cell<u32>>,
    answers: Rc<RefCell<Vec<bool>>>,
}

fn counts(ui: &App) -> Counts {
    let c = Counts::default();
    let x = c.settings.clone();
    ui.on_settings_changed(move || x.set(x.get() + 1));
    let x = c.access.clone();
    ui.on_mcp_access_changed(move || x.set(x.get() + 1));
    let x = c.regen.clone();
    ui.on_regenerate_token(move || x.set(x.get() + 1));
    let x = c.copy.clone();
    ui.on_copy_mcp_command(move || x.set(x.get() + 1));
    let x = c.clear.clone();
    ui.on_clear_activity(move || x.set(x.get() + 1));
    let x = c.answers.clone();
    ui.on_consent_answered(move |a| x.borrow_mut().push(a));
    c
}

fn lit(p: &Pt) -> (f32, f32) {
    (p.x, p.y)
}

// ---------------------------------------------------------------- the page

#[test]
fn agent_access_defaults_off_and_emits_settings_changed_once() {
    let f = Fixture::new(AGENTS);
    let c = counts(&f.ui);
    assert!(!f.ui.get_mcp_enabled() && !f.ui.get_mcp_can_stop_user(), "default off");
    f.click(|ui| ui.get_mcp_toggle_at());
    assert_eq!((f.ui.get_mcp_enabled(), c.settings.get(), c.access.get()), (true, 1, 1));
    f.click(|ui| ui.get_mcp_toggle_at());
    assert_eq!((f.ui.get_mcp_enabled(), c.settings.get(), c.access.get()), (false, 2, 2));
    // the second switch saves too, but does not start or stop the server
    f.click(|ui| ui.get_mcp_stop_at());
    assert_eq!((f.ui.get_mcp_can_stop_user(), c.settings.get(), c.access.get()), (true, 3, 2));
    f.click(|ui| ui.get_mcp_stop_at());
    assert_eq!((f.ui.get_mcp_can_stop_user(), c.settings.get(), c.access.get()), (false, 4, 2));
}

#[test]
fn after_agent_select_emits_once_per_pick_even_while_recording_and_never_on_push() {
    let f = Fixture::new(AGENTS);
    let c = counts(&f.ui);
    assert_eq!(f.ui.get_after_record_agent_index(), 0, "default is Do nothing");
    // usable while recording or busy, like the other Agents controls
    f.ui.set_recording(true);
    f.ui.set_busy(true);
    f.click(|ui| ui.get_after_agent_at());
    f.key(Key::DownArrow);
    f.key("
");
    assert_eq!((f.ui.get_after_record_agent_index(), c.settings.get()), (1, 1));
    // Down twice from Editor wraps to Do nothing; Enter commits it
    f.click(|ui| ui.get_after_agent_at());
    f.key(Key::DownArrow);
    f.key(Key::DownArrow);
    f.key("
");
    assert_eq!((f.ui.get_after_record_agent_index(), c.settings.get()), (0, 2));
    // picking the shown value again emits nothing
    f.click(|ui| ui.get_after_agent_at());
    f.key("
");
    assert_eq!((f.ui.get_after_record_agent_index(), c.settings.get()), (0, 2));
    // Rust pushes never echo
    f.ui.set_after_record_agent_index(2);
    f.shot();
    f.ui.set_after_record_agent_index(1);
    f.shot();
    assert_eq!((f.ui.get_after_record_agent_index(), c.settings.get(), c.access.get()), (1, 2, 0));
}

#[test]
fn programmatic_updates_do_not_echo_anything() {
    let f = Fixture::new(AGENTS);
    let c = counts(&f.ui);
    for page in [AGENTS, 1, AGENTS] {
        f.ui.set_page(page);
        f.ui.set_mcp_enabled(true);
        f.ui.set_mcp_can_stop_user(true);
        f.ui.set_mcp_state("Another recorder window serves agents".into());
        f.ui.set_mcp_token_path("C:/x/mcp.token".into());
        f.lines(&["a", "b"]);
        f.open_consent("t", "d", "w");
        f.shot();
        f.ui.set_consent_seconds_left(5);
        f.ui.set_consent_open(false);
        f.ui.set_mcp_enabled(false);
        f.ui.set_mcp_can_stop_user(false);
        f.lines(&[]);
        f.shot();
    }
    assert_eq!((c.settings.get(), c.access.get(), c.regen.get(), c.copy.get(), c.clear.get()), (0, 0, 0, 0, 0));
    assert!(c.answers.borrow().is_empty(), "opening or closing the dialog from Rust answered it");
}

#[test]
fn keyboard_toggles_and_tab_order() {
    let f = Fixture::new(AGENTS);
    let c = counts(&f.ui);
    f.ui.set_mcp_enabled(true); // Regenerate is reachable
    f.lines(&["one"]);
    f.shot();
    f.ui.invoke_focus_after_consent(); // what closing the dialog does on this page: the first switch
    f.shot();
    assert!(f.ui.get_mcp_toggle_focused());
    f.key(" ");
    assert_eq!((f.ui.get_mcp_enabled(), c.settings.get(), c.access.get()), (false, 1, 1), "Space on the focused switch");
    f.ui.set_mcp_enabled(true);
    f.key(Key::Tab);
    assert!(f.ui.get_mcp_stop_focused() && !f.ui.get_mcp_toggle_focused());
    f.key(" ");
    assert_eq!((f.ui.get_mcp_can_stop_user(), c.settings.get(), c.access.get()), (true, 2, 1));
    f.key(Key::Tab); // After an agent's recording
    assert!(f.ui.get_after_agent_focused() && !f.ui.get_mcp_stop_focused());
    f.key(Key::Tab); // Copy
    f.key("\n");
    assert_eq!(c.copy.get(), 1);
    f.key(Key::Tab); // Regenerate
    f.key("\n");
    assert!(f.ui.get_mcp_regen_confirm_visible());
    f.key(Key::Tab); // Cancel
    f.key(Key::Tab); // Regenerate (confirm)
    f.key("\n");
    assert_eq!((c.regen.get(), f.ui.get_mcp_regen_confirm_visible()), (1, false));
    f.key(Key::Tab); // Clear
    assert!(f.ui.get_agents_clear_focused());
    f.key("\n");
    assert_eq!(c.clear.get(), 1);
}

#[test]
fn tab_scrolls_the_focused_control_into_view_and_a_press_does_not() {
    let f = Fixture::sized(1, AGENTS, 640, 480);
    let c = counts(&f.ui);
    f.ui.set_mcp_enabled(true);
    let many: Vec<String> = (0..50).map(|i| format!("2026-10-24 09:05:{i:02}  start_recording  {{\"audio\":\"mic\"}}  ok")).collect();
    f.lines(&many.iter().map(String::as_str).collect::<Vec<_>>());
    f.shot();
    assert!(f.ui.get_agents_content_height() > f.ui.get_agents_view_bottom() - f.ui.get_agents_view_top(), "the page must overflow here");
    f.ui.invoke_focus_after_consent();
    f.shot();
    assert_eq!(f.ui.get_agents_scroll_y(), 0.0);
    let inside = |f: &Fixture, tl: &Pt, br: &Pt| tl.y >= f.ui.get_agents_view_top() - 0.5 && br.y <= f.ui.get_agents_view_bottom() + 0.5;
    // Tab: switch, switch, After-agent select, Copy, Regenerate, Clear (the Clear button is far below the first screen)
    for _ in 0..5 {
        f.key(Key::Tab);
    }
    assert!(f.ui.get_agents_clear_focused());
    let (tl, br) = (f.ui.get_agents_clear_tl(), f.ui.get_agents_clear_br());
    assert!(inside(&f, &tl, &br), "Clear not scrolled into view: {:?}..{:?} in {}..{}", lit(&tl), lit(&br), f.ui.get_agents_view_top(), f.ui.get_agents_view_bottom());
    assert!(f.ui.get_agents_scroll_y() < 0.0);
    // and back with Shift+Tab: the first switch is visible again
    for _ in 0..5 {
        f.key(Key::Backtab);
    }
    assert!(f.ui.get_mcp_toggle_focused());
    let a = f.ui.get_mcp_toggle_at();
    assert!(a.y >= f.ui.get_agents_view_top() && a.y <= f.ui.get_agents_view_bottom());
    // a pointer press on a control that is only partly visible does not scroll
    f.ui.set_agents_scroll_y(-40.0);
    f.shot();
    let (before, p) = (f.ui.get_agents_scroll_y(), f.ui.get_mcp_stop_at());
    assert!(p.y > f.ui.get_agents_view_top() && p.y < f.ui.get_agents_view_bottom(), "the switch must be in view for this check");
    click(&f.win, p.x, p.y);
    f.shot();
    assert!(f.ui.get_mcp_can_stop_user(), "the click did not toggle");
    assert_eq!(f.ui.get_agents_scroll_y(), before, "a click scrolled the page");
    assert_eq!(c.settings.get(), 1);
}

#[test]
fn regenerate_needs_access_and_confirms_inline() {
    let f = Fixture::new(AGENTS);
    let c = counts(&f.ui);
    f.shot();
    assert!(!f.ui.get_mcp_regen_enabled(), "off: nothing to regenerate");
    f.click(|ui| ui.get_mcp_regen_at());
    assert!(!f.ui.get_mcp_regen_confirm_visible() && c.regen.get() == 0);
    f.ui.set_mcp_enabled(true);
    f.shot();
    assert!(f.ui.get_mcp_regen_enabled());
    f.click(|ui| ui.get_mcp_regen_at());
    assert!(f.ui.get_mcp_regen_confirm_visible());
    assert_eq!(c.regen.get(), 0, "asking is not regenerating");
    f.click(|ui| ui.get_mcp_regen_no_at());
    assert!(!f.ui.get_mcp_regen_confirm_visible() && c.regen.get() == 0);
    f.click(|ui| ui.get_mcp_regen_at());
    f.click(|ui| ui.get_mcp_regen_yes_at());
    assert_eq!((c.regen.get(), f.ui.get_mcp_regen_confirm_visible()), (1, false));
    // access switched off while the question is up: it goes away and does not come back with access
    f.click(|ui| ui.get_mcp_regen_at());
    assert!(f.ui.get_mcp_regen_confirm_visible());
    f.ui.set_mcp_enabled(false);
    f.shot();
    assert!(!f.ui.get_mcp_regen_confirm_visible());
    f.ui.set_mcp_enabled(true);
    f.shot();
    assert!(!f.ui.get_mcp_regen_confirm_visible(), "a stale question came back");
    assert_eq!(c.regen.get(), 1);
}

#[test]
fn activity_list_shows_lines_and_clear_empties() {
    let f = Fixture::new(AGENTS);
    let c = counts(&f.ui);
    f.shot();
    assert!(f.ui.get_agents_empty_visible() && !f.ui.get_agents_clear_enabled(), "empty list: hint shown, Clear off");
    f.click(|ui| ui.get_agents_clear_at());
    assert_eq!(c.clear.get(), 0, "Clear on an empty list does nothing");
    f.lines(&["newest  stop_recording  ok", "older  start_recording  error: Busy"]);
    f.shot();
    assert!(!f.ui.get_agents_empty_visible() && f.ui.get_agents_clear_enabled());
    assert_eq!(f.ui.get_agents_first_line(), "newest  stop_recording  ok");
    f.click(|ui| ui.get_agents_clear_at());
    assert_eq!(c.clear.get(), 1);
    f.lines(&[]);
    f.shot();
    assert!(f.ui.get_agents_empty_visible() && !f.ui.get_agents_clear_enabled());
}

#[test]
fn state_line_is_on_the_page_and_the_nav_row_opens_it() {
    let f = Fixture::new(0);
    f.shot();
    f.ui.set_status("ready".into());
    f.ui.set_mcp_state("Another recorder window serves agents".into());
    f.click(|ui| ui.get_agents_at());
    assert_eq!(f.ui.get_page(), AGENTS);
    f.shot();
    assert_eq!(f.ui.get_agents_state_shown(), "Another recorder window serves agents");
    assert!(f.ui.get_agents_state_height() > 0.0);
    f.ui.set_mcp_state("".into());
    f.shot();
    assert_eq!(f.ui.get_agents_state_height(), 0.0, "an empty state takes no room");
    // navigation is locked while a start or stop is in flight, like the other rows
    f.ui.set_page(0);
    f.ui.set_busy(true);
    f.click(|ui| ui.get_agents_at());
    assert_eq!(f.ui.get_page(), 0);
}

#[test]
fn agents_page_fits_the_minimum_window() {
    let f = Fixture::sized(1, AGENTS, 640, 480);
    f.ui.set_recording(true);
    f.ui.set_status("x ".repeat(150).into());
    f.shot();
    assert!(f.ui.get_page_bottom() <= f.ui.get_content_bottom(), "{} below {}", f.ui.get_page_bottom(), f.ui.get_content_bottom());
    assert!(f.ui.get_agents_view_right() <= 640.0 && f.ui.get_agents_list_right() <= f.ui.get_agents_view_right());
}

// ---------------------------------------------------------------- the dialog

#[test]
fn consent_dialog_escape_denies() {
    let f = Fixture::new(AGENTS);
    let c = counts(&f.ui);
    f.open_consent("An agent wants to start recording", "Audio: None. No time limit. Your screen will be recorded.", "");
    f.shot();
    f.key(Key::Escape);
    assert_eq!(*c.answers.borrow(), vec![false]);
}

// The keyboard can only refuse: every key path that used to reach Allow (Tab, Shift+Tab, the arrows, then Enter or
// Space; unarmed or armed; at once or after a wait) now ends in a denial, never an approval.
#[test]
fn no_key_sequence_ever_allows() {
    let (tab, back, right, left): (SharedString, SharedString, SharedString, SharedString) =
        (Key::Tab.into(), Key::Backtab.into(), Key::RightArrow.into(), Key::LeftArrow.into());
    let (enter, space): (SharedString, SharedString) = ("
".into(), " ".into());
    let seqs: Vec<Vec<SharedString>> = vec![
        vec![tab.clone()],
        vec![tab.clone(), enter.clone()],
        vec![tab.clone(), space.clone()],
        vec![back, enter.clone()],
        vec![right, enter.clone()],
        vec![left, space.clone()],
        vec![enter.clone()],
        vec![space.clone()],
    ];
    for armed_first in [false, true] {
        for wait_ms in [0u64, 100, 600] {
            for seq in &seqs {
                let f = Fixture::new(AGENTS);
                let c = counts(&f.ui);
                f.open_consent("t", "d", "");
                f.ui.set_consent_armed(armed_first);
                f.settle();
                for k in seq.iter() {
                    key(&f.win, k.clone());
                    advance(wait_ms);
                    f.ui.set_consent_armed(true); // Rust arms it after 500 ms; whatever came before
                    f.settle();
                }
                let want: Vec<bool> = if seq.contains(&enter) || seq.contains(&space) { vec![false] } else { vec![] };
                assert_eq!(*c.answers.borrow(), want, "armed first {armed_first}, wait {wait_ms} ms, keys {seq:?}");
            }
        }
    }
}

#[test]
fn consent_allow_click_is_ignored_until_armed_and_deny_always_works() {
    let f = Fixture::new(AGENTS);
    let c = counts(&f.ui);
    f.open_consent("t", "d", "");
    f.settle(); // drawn once, the clock has not moved
    assert!(!f.ui.get_consent_armed() && !f.ui.get_consent_allow_enabled());
    let p = f.ui.get_consent_allow_at();
    click(&f.win, p.x, p.y);
    f.settle();
    assert!(c.answers.borrow().is_empty(), "a click on Allow inside the first 500 ms was taken");
    key(&f.win, "
"); // Enter denies at once, also unarmed
    assert_eq!(*c.answers.borrow(), vec![false]);
}

#[test]
fn consent_escape_and_deny_work_at_once() {
    for how in ["escape", "deny click"] {
        let f = Fixture::new(AGENTS);
        let c = counts(&f.ui);
        f.open_consent("t", "d", "");
        f.settle();
        assert!(!f.ui.get_consent_armed());
        if how == "escape" {
            key(&f.win, Key::Escape);
        } else {
            let p = f.ui.get_consent_deny_at();
            click(&f.win, p.x, p.y);
        }
        assert_eq!(*c.answers.borrow(), vec![false], "{how}");
    }
}

#[test]
fn consent_backdrop_click_denies_and_the_card_absorbs_clicks() {
    let f = Fixture::new(AGENTS);
    let c = counts(&f.ui);
    f.open_consent("t", "d", "");
    f.shot();
    // inside the card, away from the buttons: nothing
    click(&f.win, f.ui.get_consent_card_left() + 10.0, f.ui.get_consent_card_top() + 10.0);
    f.shot();
    assert!(c.answers.borrow().is_empty());
    // the page behind (its title row) is covered: the click lands on the backdrop and denies
    click(&f.win, 10.0, 10.0);
    f.shot();
    assert_eq!(*c.answers.borrow(), vec![false]);
    assert!(!f.ui.get_mcp_enabled() && c.settings.get() == 0, "the click reached the page behind");
}

#[test]
fn consent_is_modal_for_keys_and_covers_the_other_dialog() {
    let f = Fixture::new(AGENTS);
    let c = counts(&f.ui);
    f.ui.invoke_focus_after_consent();
    f.shot();
    assert!(f.ui.get_mcp_toggle_focused());
    f.ui.set_replace_edit_open(true);
    let cancelled = Rc::new(Cell::new(0));
    let x = cancelled.clone();
    f.ui.on_replace_edit_cancelled(move || x.set(x.get() + 1));
    f.open_consent("t", "d", "");
    f.ui.set_consent_armed(true);
    f.shot();
    // a key that would toggle the focused switch behind goes to the dialog (Deny)
    f.key(" ");
    assert!(!f.ui.get_mcp_enabled() && c.settings.get() == 0, "a key reached the page behind the dialog");
    assert_eq!(*c.answers.borrow(), vec![false]);
    f.ui.set_consent_open(false);
    f.open_consent("t", "d", "");
    f.shot();
    // the consent dialog is on top of the replace-edit dialog: its Deny button gets the click
    let p = f.ui.get_consent_deny_at();
    click(&f.win, p.x, p.y);
    assert_eq!((c.answers.borrow().len(), cancelled.get()), (2, 0));
}

#[test]
fn closing_the_dialog_returns_focus_to_a_harmless_control_on_the_agents_page() {
    let f = Fixture::new(AGENTS);
    f.open_consent("t", "d", "");
    f.shot();
    f.ui.set_consent_open(false);
    f.ui.invoke_focus_after_consent();
    f.shot();
    assert!(f.ui.get_mcp_toggle_focused());
    // on another page nothing is focused by it (never REC, whose Space/Enter would start a recording)
    let g = Fixture::new(1);
    g.ui.invoke_focus_after_consent();
    g.shot();
    assert!(!g.ui.get_mcp_toggle_focused());
}

// ---------------------------------------------------------------- renders

fn check_card(f: &Fixture, what: &str) {
    let (w, h) = (f.size.0 as f32, f.size.1 as f32);
    let ui = &f.ui;
    assert!(ui.get_consent_card_left() >= 0.0 && ui.get_consent_card_right() <= w, "{what}: card outside the window horizontally");
    assert!(ui.get_consent_card_top() >= 0.0 && ui.get_consent_card_bottom() <= h, "{what}: card outside the window vertically");
    assert!(ui.get_consent_detail_right() <= ui.get_consent_card_right(), "{what}: the detail text runs out of the card");
    let (a, d) = (ui.get_consent_allow_at(), ui.get_consent_deny_at());
    assert!(a.x < ui.get_consent_card_right() && d.x > ui.get_consent_card_left() && a.y < ui.get_consent_card_bottom(), "{what}: buttons outside the card");
}

#[test]
fn consent_dialog_light_dark_renders_inside_the_window() {
    let long = format!("Move \"{}.mp4\" to the Recycle Bin?", "a".repeat(70));
    // the longest name `name_ok` accepts (255 characters), no spaces to wrap at, an end that differs from its twin
    let longest = format!("Move \"{}END.mp4\" to the Recycle Bin?", "w".repeat(248));
    for (force, scheme) in [(1, "light"), (2, "dark")] {
        for (w, h, size) in [(720, 520, ""), (640, 480, "-640x480")] {
            for (name, title, detail, warning) in [
                ("start", "An agent wants to start recording", "Audio: System sound and microphone. Max 1 min 30 s. Your screen will be recorded.", ""),
                ("delete", "An agent wants to delete a recording", long.as_str(), "This recording is open in the editor."),
                ("delete-longest", "An agent wants to delete a recording", longest.as_str(), "This recording is open in the editor."),
            ] {
                let f = Fixture::sized(force, AGENTS, w, h);
                f.ui.set_summary("Fullscreen · 3840×2160 · 60 fps · HEVC".into());
                f.lines(&["2026-10-24 09:05:03  start_recording  {\"audio\":\"mic\"}  ok"]);
                f.ui.set_mcp_enabled(true);
                f.open_consent(title, detail, warning);
                f.ui.set_consent_seconds_left(42);
                f.ui.set_consent_armed(true);
                let shot = f.shot();
                check_card(&f, &format!("{name} {scheme} {w}x{h}"));
                assert_eq!(f.ui.get_consent_countdown(), "Denied automatically in 42 s");
                let first = shot.pixel(0, 0);
                assert!(shot.rgba.chunks_exact(4).any(|p| [p[0], p[1], p[2]] != first), "blank render");
                shot.save_png(&format!("consent-{name}{size}-{scheme}"));
            }
        }
    }
}

#[test]
fn agents_page_renders_light_and_dark_at_both_sizes() {
    for (force, scheme) in [(1, "light"), (2, "dark")] {
        for (w, h, size) in [(720, 520, ""), (640, 480, "-640x480")] {
            for (name, on, confirm) in [("off", false, false), ("on", true, false), ("confirm", true, true)] {
                let f = Fixture::sized(force, AGENTS, w, h);
                f.ui.set_summary("Fullscreen · 3840×2160 · 60 fps · HEVC".into());
                f.ui.set_mcp_token_path("C:/Users/Administrator/AppData/Local/recorder-rs/mcp.token".into());
                f.ui.set_mcp_enabled(on);
                f.ui.set_mcp_can_stop_user(on);
                f.ui.set_after_record_agent_index(if on { 2 } else { 0 });
                if on {
                    f.ui.set_mcp_state("Another recorder window serves agents".into());
                    f.lines(&[
                        "2026-10-24 09:07:11  delete_recording  {\"confirm\":true,\"name\":\"<invalid>\"}  error: The user denied the request",
                        "2026-10-24 09:06:40  stop_recording  {}  ok",
                        "2026-10-24 09:05:03  start_recording  {\"audio\":\"mic\",\"max_seconds\":60}  ok",
                    ]);
                }
                f.shot();
                if confirm {
                    f.click(|ui| ui.get_mcp_regen_at());
                }
                let shot = f.shot();
                let first = shot.pixel(0, 0);
                assert!(shot.rgba.chunks_exact(4).any(|p| [p[0], p[1], p[2]] != first), "blank render");
                shot.save_png(&format!("agents-{name}{size}-{scheme}"));
            }
        }
    }
}

#[test]
fn armed_allow_click_allows_once() {
    let f = Fixture::new(AGENTS);
    let c = counts(&f.ui);
    f.open_consent("t", "d", "");
    f.ui.set_consent_armed(true);
    f.shot();
    let p = f.ui.get_consent_allow_at();
    click(&f.win, p.x, p.y);
    assert_eq!(*c.answers.borrow(), vec![true]);
}
