//! The microphone picker on the Audio page, over a fake device list and preview.

use std::cell::{Cell, RefCell};
use std::time::Duration;

use gpui::TestAppContext;
use recorder::audio::{devices::InputDevice, preview::Level};
use recorder::settings::{MicChoice, Settings};

use super::Ui;
use crate::mic::{labels, MicDeps};

thread_local! {
    /// The microphone of every preview opened, in order.
    static OPENED: RefCell<Vec<Option<String>>> = const { RefCell::new(Vec::new()) };
    static DROPPED: Cell<usize> = const { Cell::new(0) };
    static ERROR: RefCell<Option<String>> = const { RefCell::new(None) };
    static LEVEL: Cell<f32> = const { Cell::new(0.) };
}

struct Fake;

impl Level for Fake {
    fn level(&self) -> f32 {
        LEVEL.get()
    }
    fn error(&self) -> Option<String> {
        ERROR.with_borrow(Clone::clone)
    }
    fn fell_back(&self) -> bool {
        false
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        DROPPED.set(DROPPED.get() + 1);
    }
}

fn device(id: &str, name: &str) -> InputDevice {
    InputDevice { id: id.into(), name: name.into(), is_default: false }
}

fn list() -> Result<Vec<InputDevice>, String> {
    Ok(vec![device("a", "Desk mic"), device("b", "Headset")])
}

/// No test reaches a sound server.
pub(super) fn inert() -> MicDeps {
    MicDeps {
        list,
        preview: |mic| {
            OPENED.with_borrow_mut(|o| o.push(mic));
            Box::new(Fake)
        },
    }
}

/// Every preview from now on reports `e`.
pub(super) fn fail_previews(e: &str) {
    ERROR.set(Some(e.into()));
}

/// Previews opened and dropped so far.
pub(super) fn previews() -> (usize, usize) {
    (OPENED.with_borrow(Vec::len), DROPPED.get())
}

fn open<'a>(cx: &'a mut TestAppContext, tag: &str, settings: Settings) -> Ui<'a> {
    let mut ui = Ui::new(cx, tag, settings);
    ui.click("nav-Audio");
    ui
}

fn pick(ui: &mut Ui, keys: &str) -> Option<MicChoice> {
    ui.click("mic-select");
    ui.cx.simulate_keystrokes(keys);
    ui.cx.run_until_parked();
    ui.saved().mic
}

fn tick(ui: &mut Ui) {
    ui.cx.executor().advance_clock(Duration::from_millis(150));
    ui.cx.run_until_parked();
}

#[gpui::test]
fn picks_and_saves_a_microphone(cx: &mut TestAppContext) {
    let mut ui = open(cx, "mic-pick", Settings::default());
    assert_eq!(labels(&list().unwrap(), None, true), ["System default", "Desk mic", "Headset"]);
    let desk = MicChoice { id: "a".into(), name: "Desk mic".into() };
    assert_eq!(pick(&mut ui, "down enter"), Some(desk));
    assert_eq!(OPENED.with_borrow(|o| o.last().cloned()), Some(Some("a".into())), "the meter follows the pick");
    assert_eq!(previews(), (2, 1));
    assert_eq!(pick(&mut ui, "up enter"), None);
}

#[gpui::test]
fn a_missing_saved_mic_stays_listed_with_a_notice(cx: &mut TestAppContext) {
    let gone = MicChoice { id: "gone".into(), name: "Old mic".into() };
    assert_eq!(labels(&list().unwrap(), Some(&gone), true)[3], "Old mic (not connected)");
    assert_eq!(labels(&[], Some(&gone), false)[1], "Old mic", "not missing before the list arrives");
    let mut ui = open(cx, "mic-missing", Settings { mic: Some(gone.clone()), ..Settings::default() });
    ui.at("mic-notice");
    assert_eq!(pick(&mut ui, "enter"), Some(gone), "confirming the missing row keeps it");
}

#[gpui::test]
fn preview_runs_only_while_live(cx: &mut TestAppContext) {
    let mut ui = Ui::new(cx, "mic-live", Settings::default());
    assert_eq!(previews(), (0, 0));
    ui.click("nav-Audio");
    assert_eq!(previews(), (1, 0));
    LEVEL.set(0.5);
    tick(&mut ui);
    let (bar, fill) = (ui.at("mic-level"), ui.at("mic-level-fill"));
    assert!((fill.size.width / bar.size.width - 0.5).abs() < 0.02);
    ui.click("nav-Video");
    assert_eq!(previews(), (1, 1), "another page");
    ui.click("nav-Audio");
    ui.set(|s, _| s.window_hidden = true);
    assert_eq!(previews(), (2, 2), "hidden window");
    ui.set(|s, _| s.window_hidden = false);
    ui.set(|s, _| s.recording = true);
    assert_eq!(previews(), (3, 3), "recording");
    ui.set(|s, _| s.recording = false);
    assert_eq!(previews(), (4, 3));
}

#[gpui::test]
fn locked_while_recording(cx: &mut TestAppContext) {
    let mut ui = open(cx, "mic-locked", Settings::default());
    ui.set(|s, _| s.recording = true);
    assert_eq!(pick(&mut ui, "down enter"), None);
    assert!(ui.hover_shows("mic-select", "hint"));
}

#[gpui::test]
fn a_preview_error_is_shown(cx: &mut TestAppContext) {
    let mut ui = open(cx, "mic-error", Settings::default());
    assert!(ui.cx.debug_bounds("mic-notice").is_none());
    ERROR.set(Some("The microphone preview stopped".into()));
    tick(&mut ui);
    ui.at("mic-notice");
}
