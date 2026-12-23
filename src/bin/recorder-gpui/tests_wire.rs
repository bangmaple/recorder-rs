//! The Windows surfaces wired into recording, pages, tray and shutdown, against the fake openers.

use std::cell::Cell;

use gpui::{TestAppContext, VisualTestContext};
use recorder::app::{
    area_select::{self as area, Purpose},
    hotkey::HotAction,
    indicator as strip,
    record::Host,
};
use recorder::capture::RectPx;
use recorder::meeting::MeetingApp;
use recorder::settings::{AreaSel, RecordMode, Settings};

use super::record::{press_rec, pump, rec_ui, run};
use super::Ui;
use crate::{host::with_host, lifecycle, win};

const PICK: RectPx = RectPx { x: 100, y: 50, w: 400, h: 300 };

fn area_mode() -> Settings {
    Settings { record_mode: RecordMode::Area, ..Settings::default() }
}

/// The selector answers at once with `PICK` on the fake monitor, or cancels.
fn selector(answer: bool) {
    area::fake::install(answer.then(|| (r"\\.\DISPLAY1".to_string(), 65537, PICK)));
}

fn opened() -> Vec<Purpose> {
    area::fake::OPENED.with(|o| o.borrow().clone())
}

fn saved(ui: &mut Ui) -> Option<AreaSel> {
    ui.get(|s| s.settings().area)
}

#[gpui::test]
fn rec_in_area_mode_opens_the_selector_then_records_with_an_outline(cx: &mut TestAppContext) {
    let (mut ui, _counts, _out) = rec_ui(cx, "wire-rec", area_mode());
    selector(true);
    press_rec(&mut ui, true);
    assert_eq!(opened(), [Purpose::Record]);
    let a = saved(&mut ui).expect("area saved");
    assert_eq!((a.x, a.y, a.w, a.h, a.mon_w, a.mon_h), (100, 50, 400, 300, 1920, 1080));
    assert!(area::outline_shown(), "outline shown while recording an area");
    press_rec(&mut ui, false);
    assert!(!area::outline_shown(), "outline hidden after stop");
}

#[gpui::test]
fn selector_cancel_records_nothing(cx: &mut TestAppContext) {
    let (mut ui, counts, _out) = rec_ui(cx, "wire-cancel", area_mode());
    selector(false);
    ui.click("rec");
    pump(&mut ui, "selector", |_| !opened().is_empty());
    pump(&mut ui, "idle", |s| !s.busy && !s.recording);
    assert_eq!(saved(&mut ui), None);
    assert_eq!(counts.starts(), 0);
}

#[gpui::test]
fn the_area_tile_and_change_area_open_the_selector_and_save(cx: &mut TestAppContext) {
    let (mut ui, _counts, _out) = rec_ui(cx, "wire-tile", Settings::default());
    selector(true);
    ui.click("tile-0");
    pump(&mut ui, "area", |s| s.settings().area.is_some());
    assert_eq!(opened(), [Purpose::Record]);
    assert!(!ui.get(|s| s.recording), "picking a mode does not record");
    ui.click("change-area");
    assert_eq!(opened(), [Purpose::Record, Purpose::Record]);
}

#[gpui::test]
fn a_region_screenshot_uses_the_selector(cx: &mut TestAppContext) {
    let (mut ui, _counts, _out) = rec_ui(cx, "wire-shot", Settings::default());
    selector(true);
    run(&mut ui, HotAction::RegionShot);
    assert_eq!(opened(), [Purpose::Shot]);
    pump(&mut ui, "shot", |s| s.status.starts_with("Screenshot saved"));
}

#[gpui::test]
fn quitting_takes_the_outline_down(cx: &mut TestAppContext) {
    let (mut ui, _counts, _out) = rec_ui(cx, "wire-quit", area_mode());
    selector(true);
    press_rec(&mut ui, true);
    assert!(area::outline_shown());
    let state = ui.fx.state.clone();
    ui.cx.update(|_, cx| lifecycle::on_quit(&state, cx));
    assert!(!area::outline_shown());
}

#[gpui::test]
fn without_the_capability_the_area_surfaces_stay_off(cx: &mut TestAppContext) {
    let (mut ui, _counts, _out) = rec_ui(cx, "wire-linux", area_mode());
    selector(true);
    ui.set(|s, _| s.reasons = recorder::app::caps::Reasons::new(super::record::no));
    ui.click("rec");
    pump(&mut ui, "idle", |s| !s.busy);
    assert!(opened().is_empty() && !ui.get(|s| s.recording));
    assert_eq!(saved(&mut ui), None);
}

#[gpui::test]
fn the_host_drives_the_meeting_strip(cx: &mut TestAppContext) {
    let (ui, _counts, _out) = rec_ui(cx, "wire-strip", Settings::default());
    strip::fake::install();
    strip::show(strip::StripFor::Meeting(MeetingApp::Zoom), Box::new(|| {})).unwrap();
    let state = ui.fx.state.clone();
    ui.cx.update(|_, cx| {
        with_host(&state, cx, |h, _| {
            assert!(h.indicator_shown());
            h.tick_indicator(61, false);
            h.hide_indicator();
            assert!(!h.indicator_shown());
        })
    });
    assert_eq!(strip::fake::last_set().map(|s| s.1).as_deref(), Some("00:01:01"));
}

thread_local! {
    static PREVIEWS: Cell<u32> = const { Cell::new(0) };
}

#[gpui::test]
fn the_preview_button_previews_the_camera(cx: &mut TestAppContext) {
    let (mut ui, _counts, _out) = rec_ui(cx, "wire-cam", Settings::default());
    ui.set(|s, _| s.sys.preview = |_| PREVIEWS.with(|p| p.set(p.get() + 1)));
    ui.set(|s, _| s.page = crate::state::Page::Video);
    ui.cx.simulate_resize(gpui::size(gpui::px(720.), gpui::px(2000.)));
    ui.cx.run_until_parked();
    ui.click("webcam-preview");
    assert_eq!(PREVIEWS.with(Cell::get), 1);
}

#[gpui::test]
fn tab_reaches_the_home_tabs(cx: &mut TestAppContext) {
    let mut ui = Ui::new(cx, "wire-tab", Settings::default());
    for _ in 0..40 {
        ui.cx.simulate_keystrokes("tab right");
        if ui.get(|s| s.home_tab) != 0 {
            return;
        }
    }
    panic!("Tab never reached the tab strip");
}

#[gpui::test]
fn with_a_tray_closing_the_main_window_does_not_quit(cx: &mut TestAppContext) {
    let main = cx.add_window(|_, _| gpui::Empty);
    let quits = std::rc::Rc::new(Cell::new(0));
    let seen = quits.clone();
    cx.update(|cx| win::quit_with_main_window(main.window_id(), |_| true, move |_| seen.set(seen.get() + 1), cx));
    VisualTestContext::from_window(main.into(), cx).update(|window, _| window.remove_window());
    cx.run_until_parked();
    assert_eq!(quits.get(), 0);
}
