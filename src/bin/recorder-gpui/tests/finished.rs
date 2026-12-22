//! The finished card: what appears, and what its buttons reach.

use std::{
    cell::RefCell,
    path::{Path, PathBuf},
};

use gpui::TestAppContext;
use recorder::app::record::testkit::TempDir;
use recorder::settings::{AfterRecord, Settings};

use super::record::{pump, rec_ui};
use super::Ui;
use crate::host::with_host;

const ACTIONS: [&str; 9] = [
    "finished-play",
    "finished-folder",
    "finished-edit",
    "finished-shrink",
    "finished-copy-file",
    "finished-copy-path",
    "finished-transcript",
    "finished-workflow",
    "finished-dismiss",
];

thread_local! {
    static SEEN: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

fn saw(line: String) {
    SEEN.with(|s| s.borrow_mut().push(line));
}

fn seen() -> Vec<String> {
    SEEN.with(|s| std::mem::take(&mut *s.borrow_mut()))
}

/// The shell after a recording saved as `name` has landed.
fn finished<'a>(cx: &'a mut TestAppContext, tag: &str, name: &str, settings: Settings) -> (Ui<'a>, PathBuf, TempDir) {
    let (mut ui, _counts, out) = rec_ui(cx, tag, settings);
    ui.set(|s, _| {
        s.sys.notify = |title, body| saw(format!("notify {title} {body}"));
        s.sys.play = |p: &Path| {
            saw(format!("play {}", p.display()));
            Ok(())
        };
        s.sys.copy_file = |p| {
            saw(format!("file {}", p.display()));
            Ok(())
        };
        s.no_whisper = "";
    });
    seen();
    let path = out.0.join(name);
    std::fs::write(&path, b"data").unwrap();
    let state = ui.fx.state.clone();
    let landed = path.clone();
    ui.cx.update(|_, cx| with_host(&state, cx, |h, c| c.finish_stop_for_test(h, landed, None, false, None)));
    pump(&mut ui, "card", |s| s.finished.is_some());
    (ui, path, out)
}

#[gpui::test]
fn finished_card_shows_and_notifies(cx: &mut TestAppContext) {
    let (mut ui, _path, _out) = finished(cx, "card", "a.mp4", Settings::default());
    for id in ACTIONS {
        ui.at(id);
    }
    assert!(ui.cx.debug_bounds("finished-open-editor-instead").is_none());
    assert_eq!(seen(), ["notify Recording saved a.mp4"]);
    assert_eq!(ui.cx.update(|_, cx| cx.windows().len()), 1);
    assert_eq!(ui.get(|s| s.finished.as_ref().map(|c| c.size_bytes)), Some(4));
    // out of the way while the next one records
    ui.set(|s, _| s.recording = true);
    ui.cx.run_until_parked();
    assert!(ui.cx.debug_bounds("finished-card").is_none());
}

#[gpui::test]
fn card_actions_reach_the_file(cx: &mut TestAppContext) {
    let (mut ui, path, out) = finished(cx, "card-acts", "a.mp4", Settings::default());
    let srt = path.with_extension("srt");
    std::fs::write(&srt, b"1").unwrap();
    seen();
    for id in ["finished-play", "finished-folder", "finished-transcript", "finished-copy-file"] {
        ui.click(id);
    }
    let shown = |p: &Path| p.display().to_string();
    assert_eq!(
        seen(),
        [
            format!("play {}", shown(&path)),
            format!("play {}", shown(&out.0)),
            format!("play {}", shown(&srt)),
            format!("file {}", shown(&path)),
        ]
    );
    ui.click("finished-copy-path");
    let text = ui.cx.update(|_, cx| cx.read_from_clipboard().and_then(|c| c.text()));
    assert_eq!(text, Some(shown(&path)));
    ui.click("finished-dismiss");
    assert!(ui.get(|s| s.finished.is_none()));
    assert!(ui.cx.debug_bounds("finished-card").is_none());
}

#[gpui::test]
fn audio_card_has_no_video_actions(cx: &mut TestAppContext) {
    let (mut ui, _path, _out) = finished(cx, "card-audio", "a.m4a", Settings::default());
    ui.at("finished-play");
    assert!(ui.cx.debug_bounds("finished-edit").is_none());
    assert!(ui.cx.debug_bounds("finished-shrink").is_none());
}

#[gpui::test]
fn upgrade_offer_restores_the_editor(cx: &mut TestAppContext) {
    let settings = Settings { guide_undo_offer: true, ..Settings::default() };
    let (mut ui, _path, _out) = finished(cx, "card-undo", "a.mp4", settings);
    ui.click("finished-open-editor-instead");
    let saved = ui.saved();
    assert_eq!((saved.after_record, saved.guide_undo_offer), (AfterRecord::Editor, false));
    assert!(ui.cx.debug_bounds("finished-open-editor-instead").is_none());
}

#[gpui::test]
fn dismissing_the_card_ends_the_upgrade_offer(cx: &mut TestAppContext) {
    let settings = Settings { guide_undo_offer: true, ..Settings::default() };
    let (mut ui, _path, _out) = finished(cx, "card-undo-no", "a.mp4", settings);
    ui.click("finished-dismiss");
    let saved = ui.saved();
    assert_eq!((saved.after_record, saved.guide_undo_offer), (AfterRecord::Guide, false));
}
