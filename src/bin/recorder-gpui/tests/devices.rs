//! The device dialog and the window picker over fake devices and a fake window list: no ffmpeg, no real window.

use std::{
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

use gpui::{px, size, TestAppContext};
use recorder::app::devices::{Deps, Rgba};
use recorder::capture::{
    dshow::{DevEntry, DevKind, PREVIEW_H, PREVIEW_W},
    windows::{RawWin, WindowSource},
};
use recorder::settings::{DevFmt, RecordMode, Settings};

use super::Ui;
use crate::{host, state::AppState};

static LISTED: AtomicUsize = AtomicUsize::new(0);

/// Used by one test only.
fn counted(a: &str, b: &AtomicBool) -> Result<Vec<DevEntry>, String> {
    LISTED.fetch_add(1, Ordering::SeqCst);
    list(a, b)
}

fn list(_: &str, _: &AtomicBool) -> Result<Vec<DevEntry>, String> {
    Ok(vec![
        DevEntry { name: "Cam Link".into(), alt: "@device_cam".into(), kind: DevKind::Video },
        DevEntry { name: "Bad".into(), alt: "bad\"name".into(), kind: DevKind::Video },
    ])
}

fn no_devices(_: &str, _: &AtomicBool) -> Result<Vec<DevEntry>, String> {
    Ok(Vec::new())
}

fn options(_: &str, _: &str, _: &AtomicBool) -> Result<Vec<DevFmt>, String> {
    Ok(vec![DevFmt { w: 1280, h: 720, fps: 60, codec: "mjpeg".into() }])
}

fn frame(_: &str, _: &str, _: Option<&DevFmt>, _: &AtomicBool) -> Rgba {
    Ok(vec![90; (PREVIEW_W * PREVIEW_H * 4) as usize])
}

struct Desktop;
impl WindowSource for Desktop {
    fn list(&self) -> Vec<RawWin> {
        let win = |hwnd, title: &str, exe: &str, minimized| RawWin {
            hwnd,
            pid: hwnd as u32,
            title: title.into(),
            exe: exe.into(),
            visible: true,
            cloaked: false,
            tool: false,
            minimized,
            w: 800,
            h: 600,
            own: false,
        };
        vec![win(7, "Notes", "notepad.exe", false), win(8, "Sheet", "calc.exe", true)]
    }
}

/// No test lists real devices or windows.
pub(super) fn inert(s: &mut AppState) {
    s.devices.picker.deps = Deps { list: no_devices, options, preview: frame };
    s.devices.source = Arc::new(Desktop);
}

fn open<'a>(cx: &'a mut TestAppContext, tag: &str) -> Ui<'a> {
    let ui = Ui::new(cx, tag, Settings::default());
    let state = ui.fx.state.clone();
    ui.cx.update(|_, cx| {
        state.update(cx, |s, _| s.devices.picker.deps = Deps { list, options, preview: frame });
        host::start_loops(state.clone(), cx);
    });
    ui.cx.simulate_resize(size(px(720.), px(900.)));
    ui.cx.run_until_parked();
    ui
}

fn wait(ui: &mut Ui, done: impl Fn(&AppState) -> bool) {
    for _ in 0..500 {
        if ui.get(&done) {
            return;
        }
        std::thread::sleep(Duration::from_millis(4));
        ui.cx.executor().advance_clock(Duration::from_millis(25));
        ui.cx.run_until_parked();
    }
    panic!("it never happened");
}

fn open_device(ui: &mut Ui) {
    ui.click("seg-hdmi");
    wait(ui, |s| s.devices.preview.is_some() && !s.devices.picker.model.working);
}

#[gpui::test]
fn devices_are_listed_only_on_open_and_ok_saves(cx: &mut TestAppContext) {
    let mut ui = open(cx, "dev-ok");
    ui.set(|s, _| s.devices.picker.deps.list = counted);
    assert_eq!(LISTED.load(Ordering::SeqCst), 0);
    open_device(&mut ui);
    assert_eq!(LISTED.load(Ordering::SeqCst), 1);
    ui.at("device-preview");
    ui.cx.simulate_resize(size(px(640.), px(480.)));
    ui.cx.run_until_parked();
    super::sweep::inside(&mut ui, 640., 480., &["device-dialog", "device-refresh", "device-cancel", "device-ok"]);
    ui.click("device-ok");
    assert!(ui.cx.debug_bounds("device-dialog").is_none());
    assert!(ui.get(|s| s.devices.preview.is_none()), "the frame is dropped with the dialog");
    let saved = ui.saved();
    assert_eq!((saved.record_mode, saved.device_video.as_deref()), (RecordMode::Device, Some("@device_cam")));
    assert!(ui.get(|s| s.summary.contains("Cam Link")), "{}", ui.get(|s| s.summary.to_string()));
}

#[gpui::test]
fn an_unusable_name_is_refused_and_escape_cancels(cx: &mut TestAppContext) {
    let mut ui = open(cx, "dev-bad");
    open_device(&mut ui);
    let old = ui.get(|s| s.devices.preview.clone()).unwrap();
    ui.set(|s, cx| {
        let saved = Settings::default();
        let post: recorder::app::devices::DevicePost = Arc::new(|_| true);
        s.devices.picker.picked(0, 1, &saved, &post);
        cx.notify();
    });
    ui.click("device-ok");
    ui.at("device-dialog");
    assert_eq!(ui.saved().device_video, None);
    ui.press("escape");
    assert!(ui.cx.debug_bounds("device-dialog").is_none());
    assert!(ui.get(|s| s.devices.preview.as_ref().is_none_or(|p| !Arc::ptr_eq(p, &old))));
}

#[gpui::test]
fn the_picker_searches_and_escape_records_nothing(cx: &mut TestAppContext) {
    let mut ui = open(cx, "pick-search");
    ui.click("tile-2");
    wait(&mut ui, |s| s.devices.windows.open);
    ui.cx.run_until_parked();
    ui.cx.simulate_resize(size(px(640.), px(480.)));
    ui.cx.run_until_parked();
    super::sweep::inside(&mut ui, 640., 480., &["window-picker", "window-search"]);
    ui.at("window-row-1");
    ui.click("window-row-1");
    assert!(ui.get(|s| s.devices.windows.open), "a minimised window cannot be chosen");
    ui.click("window-search");
    ui.cx.simulate_input("note");
    ui.cx.run_until_parked();
    assert_eq!(ui.get(|s| s.devices.windows.rows().count()), 1);
    ui.press("escape");
    assert!(ui.get(|s| !s.devices.windows.open && s.store.stash.window_exe.is_none()));
}

#[gpui::test]
fn the_chosen_window_is_what_window_mode_records(cx: &mut TestAppContext) {
    let mut ui = open(cx, "pick-choose");
    ui.click("tile-2");
    wait(&mut ui, |s| s.devices.windows.open);
    ui.cx.run_until_parked();
    ui.click("window-row-0");
    let saved = ui.saved();
    assert_eq!((saved.record_mode, saved.window_exe.as_deref()), (RecordMode::Window, Some("notepad.exe")));
    assert_eq!(crate::devices::chosen_window("notepad.exe"), Some(7));
    assert_eq!(crate::devices::chosen_window("calc.exe"), None);
}

#[gpui::test]
fn arrows_never_leave_the_device_dialog(cx: &mut TestAppContext) {
    let mut ui = open(cx, "dev-arrows");
    for n in 1..=8 {
        open_device(&mut ui);
        for _ in 0..n {
            ui.press("right");
        }
        ui.press("escape");
        assert!(ui.cx.debug_bounds("device-dialog").is_none(), "{n} x right left the dialog");
    }
}

#[gpui::test]
fn arrows_never_leave_the_window_picker(cx: &mut TestAppContext) {
    let mut ui = open(cx, "pick-arrows");
    for n in 1..=8 {
        ui.click("tile-2");
        wait(&mut ui, |s| s.devices.windows.open);
        ui.cx.run_until_parked();
        // off the search field, which keeps the arrows for its caret
        ui.press("tab");
        for _ in 0..n {
            ui.press("right");
        }
        ui.press("escape");
        assert!(ui.get(|s| !s.devices.windows.open), "{n} x right left the picker");
    }
}

#[gpui::test]
fn a_disabled_button_does_not_drop_the_focus_behind_the_dialog(cx: &mut TestAppContext) {
    let mut ui = open(cx, "dev-lost");
    open_device(&mut ui);
    // Refresh: it disables itself while it works
    ui.press("shift-tab");
    ui.press("enter");
    assert!(ui.get(|s| s.devices.picker.model.working));
    ui.press("tab");
    ui.press("escape");
    assert!(ui.cx.debug_bounds("device-dialog").is_none());
}

#[gpui::test]
fn a_device_dropdown_still_works_from_the_keyboard(cx: &mut TestAppContext) {
    let mut ui = open(cx, "dev-select");
    open_device(&mut ui);
    for _ in 0..4 {
        ui.press("shift-tab");
    }
    ui.keys("enter");
    ui.keys("down");
    ui.keys("enter");
    assert_eq!(ui.get(|s| s.devices.picker.model.video_index), 1);
}
