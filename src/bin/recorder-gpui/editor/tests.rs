use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicUsize, Ordering},
        MutexGuard,
    },
    time::Duration,
};

// Items are named one by one: `use gpui::*` would shadow `#[test]`.
use gpui::{px, size, AppContext, Bounds, Entity, Pixels, TestAppContext, VisualTestContext};
use gpui_component::{dialog::Confirm, Root, WindowExt};
use recorder::app::{
    editor::Edit,
    preview::{self, Pixels as Frame},
};
use recorder::app::record::Host as _;
use recorder::editor::probe::MediaInfo;
use recorder::settings::AfterRecord;

use super::model::{render_image, EditorDeps};
use crate::{
    host::{busy, with_host},
    shell::Shell,
    state::{AppState, Page},
    tests::{app_names, lang_lock, temp_settings, yes},
};

static DIALOGS: AtomicUsize = AtomicUsize::new(0);

fn ten_seconds(_: &Path) -> Result<MediaInfo, String> {
    Ok(MediaInfo {
        duration_s: 10.0,
        width: 1280,
        height: 720,
        fps: 30.0,
        fps_num: 30,
        fps_den: 1,
        pix_fmt: "yuv420p".into(),
        vcodec: "h264".into(),
        acodec: None,
        bit_rate: None,
        size_bytes: 0,
    })
}

/// No ffmpeg, no rfd, no thread: a job runs where it is started.
pub(crate) fn fakes() -> EditorDeps {
    EditorDeps {
        spawn: |job| {
            job();
            Ok(())
        },
        read_clip: ten_seconds,
        preview_run: |work| preview::failed(work, "no ffmpeg in tests"),
        files: |_| {
            DIALOGS.fetch_add(1, Ordering::SeqCst);
            vec![PathBuf::from("/v/b.mp4")]
        },
        ..EditorDeps::default()
    }
}

/// The shell with the Editor page open, in a window of `width` x `height`.
pub(super) fn editor<'a>(
    cx: &'a mut TestAppContext,
    tag: &str,
    width: f32,
    height: f32,
) -> (Entity<AppState>, &'a mut VisualTestContext, MutexGuard<'static, ()>) {
    let lang = lang_lock();
    app_names();
    cx.update(gpui_component::init);
    let path = temp_settings(tag);
    // the editor lives in the full layout
    std::fs::write(&path, r#"{"ui_mode":"advanced"}"#).expect("settings");
    let state = cx.new(|cx| AppState::new(path.clone(), Some((1920, 1080)), yes, || vec!["en-US".into()], crate::tests::test_ctx(), cx));
    state.update(cx, |s, _| {
        s.ed.deps = fakes();
        s.model_folder = path.with_file_name("models");
        s.page = Page::Editor;
    });
    let shown = state.clone();
    let (_, cx) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| Shell::new(shown, window, cx));
        Root::new(view, window, cx)
    });
    cx.update(|window, _| window.activate_window());
    cx.simulate_resize(size(px(width), px(height)));
    cx.run_until_parked();
    (state, cx, lang)
}

pub(super) fn open(state: &Entity<AppState>, cx: &mut VisualTestContext, path: &str) {
    state.update(cx, |s, cx| s.open_editor(vec![PathBuf::from(path)], cx));
    cx.run_until_parked();
}

pub(super) fn parts(state: &Entity<AppState>, cx: &mut VisualTestContext) -> usize {
    state.read_with(cx, |s, _| s.ed.editor.view().map_or(0, |v| v.segments.len()))
}

#[track_caller]
pub(super) fn at(cx: &mut VisualTestContext, selector: &'static str) -> Bounds<Pixels> {
    cx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is not drawn"))
}

#[test]
fn render_image_is_bgra() {
    let image = render_image(&Frame {
        width: 1,
        height: 1,
        rgba: vec![10, 20, 30, 255],
    });
    assert_eq!(image.as_bytes(0), Some(&[30u8, 20, 10, 255][..]));
}

#[gpui::test]
fn opening_a_clip_replaces_the_empty_state(cx: &mut TestAppContext) {
    let (state, cx, _lang) = editor(cx, "editor-open", 720., 520.);
    at(cx, "editor-empty");
    state.update(cx, |s, cx| {
        s.page = Page::Home;
        cx.notify();
    });
    open(&state, cx, "/v/a.mp4");
    at(cx, "editor-body");
    state.read_with(cx, |s, _| {
        assert_eq!(s.page, Page::Editor);
        assert_eq!(s.status, "", "\"Opening a.mp4\" stayed");
        // the preview's work ran off the UI and its answer came back
        assert_eq!(s.ed.preview.note(), "Preview failed: no ffmpeg in tests");
    });
}

#[gpui::test]
fn a_second_open_asks_before_replacing(cx: &mut TestAppContext) {
    let (state, cx, _lang) = editor(cx, "editor-replace", 720., 520.);
    open(&state, cx, "/v/a.mp4");
    state.update(cx, |s, cx| {
        s.edit_session(Edit::Seek(0.5), cx);
        s.edit_session(Edit::Split, cx);
    });
    cx.run_until_parked();
    assert_eq!(parts(&state, cx), 2);
    for (key, left) in [("escape", 2), ("replace", 1)] {
        open(&state, cx, "/v/c.mp4");
        assert!(state.read_with(cx, |s, _| s.ed.replace_open));
        at(cx, "replace-question");
        match key {
            "escape" => cx.simulate_keystrokes(key),
            _ => {
                let replace = at(cx, "replace-ok");
                cx.simulate_click(replace.center(), Default::default());
            }
        }
        cx.run_until_parked();
        // the closed dialog animates out before the next question
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        assert!(!state.read_with(cx, |s, _| s.ed.replace_open), "{key}");
        assert!(!cx.update(|window, cx| window.has_active_dialog(cx)), "{key}");
        assert_eq!(parts(&state, cx), left, "{key}");
    }
}

#[gpui::test]
fn add_files_opens_one_dialog_and_adds_the_pick(cx: &mut TestAppContext) {
    let (state, cx, _lang) = editor(cx, "editor-add", 720., 520.);
    let before = DIALOGS.load(Ordering::SeqCst);
    state.update(cx, |s, cx| {
        s.add_clips(None, cx);
        s.add_clips(None, cx);
    });
    cx.run_until_parked();
    assert_eq!(DIALOGS.load(Ordering::SeqCst) - before, 1);
    state.read_with(cx, |s, _| {
        assert!(!s.ed.files_open);
        assert_eq!(s.ed.editor.view().map(|v| v.clips.len()), Some(1));
    });
    // a dialog that never starts does not leave the button dead
    state.update(cx, |s, cx| {
        s.ed.deps.spawn = |_| Err("no threads left".into());
        s.add_clips(None, cx);
        assert!(!s.ed.files_open);
        assert_eq!(s.status, "Could not open the file dialog: no threads left");
    });
}

#[gpui::test]
fn a_narrow_page_shortens_the_cut_buttons(cx: &mut TestAppContext) {
    let (state, cx, _lang) = editor(cx, "editor-compact", 640., 480.);
    open(&state, cx, "/v/a.mp4");
    let (left, remove) = (at(cx, "editor-left"), at(cx, "btn-Remove"));
    assert!(remove.right() <= left.right(), "{remove:?} {left:?}");
    assert!(at(cx, "btn-Undo").right() <= left.right());
    assert!(cx.debug_bounds("btn-Remove part").is_none());
    cx.simulate_resize(size(px(1100.), px(720.)));
    cx.run_until_parked();
    at(cx, "btn-Remove part");
    at(cx, "btn-Undo cuts");
}

/// A whole key press: a focused button clicks on key up, which `simulate_keystrokes` does not send.
fn press_enter(cx: &mut VisualTestContext) {
    cx.simulate_keystrokes("enter");
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("enter").expect("keystroke"),
    });
    cx.run_until_parked();
}

#[gpui::test]
fn enter_on_the_replace_question_keeps_the_edit(cx: &mut TestAppContext) {
    let (state, cx, _lang) = editor(cx, "editor-enter", 720., 520.);
    open(&state, cx, "/v/a.mp4");
    state.update(cx, |s, cx| {
        s.edit_session(Edit::Seek(0.5), cx);
        s.edit_session(Edit::Split, cx);
    });
    // Enter on the default focus, after a click on the text, on "Replace" after Tab, and with no button to take it
    for (before, left) in [("", 2), ("click", 2), ("confirm", 2), ("tab", 1)] {
        open(&state, cx, "/v/c.mp4");
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        match before {
            "click" => {
                let text = at(cx, "replace-question");
                cx.simulate_click(text.center(), Default::default());
            }
            "tab" => cx.simulate_keystrokes(before),
            _ => {}
        }
        cx.run_until_parked();
        match before {
            // what the dialog gets from an Enter that no button takes
            "confirm" => cx.dispatch_action(Confirm { secondary: false }),
            _ => press_enter(cx),
        }
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        assert_eq!(parts(&state, cx), left, "{before}");
        assert!(!state.read_with(cx, |s, _| s.ed.replace_open), "{before}");
    }
}

#[gpui::test]
fn an_export_in_progress_keeps_its_session(cx: &mut TestAppContext) {
    let (state, cx, _lang) = editor(cx, "editor-exporting", 720., 520.);
    open(&state, cx, "/v/a.mp4");
    // clean, dirty, and a "Replace" answered after the export began
    for dirty in [false, true] {
        state.update(cx, |s, cx| {
            if dirty {
                s.edit_session(Edit::Seek(0.5), cx);
                s.edit_session(Edit::Split, cx);
            }
            s.ed.export.view.exporting = true;
        });
        open(&state, cx, "/v/c.mp4");
        state.read_with(cx, |s, _| {
            assert!(!s.ed.replace_open, "{dirty}");
            assert_eq!(s.ed.editor.session.as_ref().map(|e| e.selected_path().to_path_buf()), Some(PathBuf::from("/v/a.mp4")), "{dirty}");
            assert_eq!(s.status, "Wait for the export to finish", "{dirty}");
        });
        state.update(cx, |s, _| s.ed.export.view.exporting = false);
    }
    open(&state, cx, "/v/c.mp4");
    state.update(cx, |s, cx| {
        assert!(s.ed.replace_open);
        s.ed.export.view.exporting = true;
        s.confirm_replace(cx);
    });
    cx.run_until_parked();
    assert_eq!(parts(&state, cx), 2);
    // a probe that was already out when the export began lands nowhere
    state.update(cx, |s, cx| {
        s.ed.export.view.exporting = false;
        s.ed.editor.session = None;
        s.open_editor(vec!["/v/c.mp4".into()], cx);
        s.ed.export.view.exporting = true;
    });
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert!(state.read_with(cx, |s, _| s.ed.editor.session.is_none()));
}

#[gpui::test]
fn after_record_editor_opens_the_editor(cx: &mut TestAppContext) {
    let (state, cx, _lang) = editor(cx, "editor-after-record", 720., 520.);
    state.update(cx, |s, cx| {
        s.page = Page::Home;
        cx.notify();
    });
    cx.update(|_, cx| {
        with_host(&state, cx, |h, _| {
            h.after_record(AfterRecord::Editor, PathBuf::from("/v/a.mp4"), "Saved".into())
        })
    });
    cx.run_until_parked();
    state.read_with(cx, |s, _| {
        assert_eq!(s.page, Page::Editor);
        assert_eq!(s.ed.editor.view().map(|v| v.clips.len()), Some(1));
    });
}

#[gpui::test]
fn transcript_waits_while_exporting(cx: &mut TestAppContext) {
    let (state, cx, _lang) = editor(cx, "editor-busy", 720., 520.);
    state.update(cx, |s, _| {
        for exporting in [false, true] {
            s.ed.export.view.exporting = exporting;
            assert_eq!(busy(s).export, exporting);
        }
    });
}

#[gpui::test]
fn the_page_keeps_its_rows_inside_the_window(cx: &mut TestAppContext) {
    let (state, cx, _lang) = editor(cx, "editor-fit", 720., 520.);
    open(&state, cx, "/v/a.mp4");
    for (w, h) in [(640., 480.), (720., 520.), (1100., 720.)] {
        cx.simulate_resize(size(px(w), px(h)));
        cx.run_until_parked();
        for (exporting, result) in [(false, ""), (true, ""), (false, "Export failed: ffmpeg exited with code 1")] {
            state.update(cx, |s, cx| {
                (s.ed.export.view.exporting, s.ed.export.view.result) = (exporting, result.into());
                cx.notify();
            });
            cx.run_until_parked();
            let (bar, left) = (at(cx, "export-bar"), at(cx, "editor-left"));
            let undo = if cx.debug_bounds("btn-Undo").is_some() { "btn-Undo" } else { "btn-Undo cuts" };
            assert!(bar.bottom() <= px(h) && bar.right() <= px(w), "{w}x{h}: {bar:?}");
            assert!(at(cx, undo).right() <= left.right(), "{w}x{h}: {left:?}");
            assert!(left.bottom() <= bar.top(), "{w}x{h}: {left:?} {bar:?}");
        }
    }
}
