use std::sync::MutexGuard;

// Items are named one by one: `use gpui::*` would shadow `#[test]`.
use gpui::{point, px, size, AppContext, Entity, Modifiers, MouseButton, TestAppContext, VisualTestContext};
use recorder::app::preview::{self, Pixels};

use super::PreviewPane;
use crate::{
    editor::{
        model::render_image,
        tests::{at, editor, fakes, open},
    },
    state::AppState,
    tests::{app_names, lang_lock, temp_settings, yes},
};

/// The pane alone in a window 300 px wide.
fn pane<'a>(
    cx: &'a mut TestAppContext,
    tag: &str,
) -> (Entity<AppState>, Entity<PreviewPane>, &'a mut VisualTestContext, MutexGuard<'static, ()>) {
    let lang = lang_lock();
    app_names();
    cx.update(gpui_component::init);
    let path = temp_settings(tag);
    // the editor lives in the full layout
    std::fs::write(&path, r#"{"ui_mode":"advanced"}"#).expect("settings");
    let state = cx.new(|cx| AppState::new(path, Some((1920, 1080)), yes, || vec!["en-US".into()], crate::tests::test_ctx(), cx));
    state.update(cx, |s, _| s.ed.deps = fakes());
    let shown = state.clone();
    let (view, cx) = cx.add_window_view(|window, cx| PreviewPane::new(shown, window, cx));
    cx.simulate_resize(size(px(300.), px(300.)));
    cx.run_until_parked();
    (state, view, cx, lang)
}

fn frame() -> std::sync::Arc<gpui::RenderImage> {
    render_image(&Pixels {
        width: 1,
        height: 1,
        rgba: vec![0, 0, 0, 255],
    })
}

fn show(state: &Entity<AppState>, cx: &mut VisualTestContext, image: Option<std::sync::Arc<gpui::RenderImage>>) {
    state.update(cx, |s, cx| {
        s.ed.image = image;
        cx.notify();
    });
    cx.run_until_parked();
}

#[gpui::test]
fn a_replaced_frame_is_dropped(cx: &mut TestAppContext) {
    let (state, view, cx, _lang) = pane(cx, "preview-drop");
    let last = frame();
    for image in [frame(), frame(), last.clone()] {
        show(&state, cx, Some(image));
    }
    let dropped = |cx: &mut VisualTestContext| view.read_with(cx, |v, _| v.dropped);
    assert_eq!(dropped(cx), 2);
    show(&state, cx, Some(last));
    assert_eq!(dropped(cx), 2);
    show(&state, cx, None);
    assert_eq!(dropped(cx), 3);
}

#[gpui::test]
fn no_image_shows_placeholder(cx: &mut TestAppContext) {
    let (state, _, cx, _lang) = pane(cx, "preview-empty");
    at(cx, "preview-placeholder");
    assert!(cx.debug_bounds("preview-image").is_none());
    show(&state, cx, Some(frame()));
    at(cx, "preview-image");
    assert!(cx.debug_bounds("preview-placeholder").is_none());
}

#[gpui::test]
fn long_note_wraps_inside_pane_empty_note_takes_no_room(cx: &mut TestAppContext) {
    let (state, _, cx, _lang) = pane(cx, "preview-note");
    let bare = at(cx, "preview-frame");
    assert!(cx.debug_bounds("preview-note").is_none());
    state.update(cx, |s, cx| {
        s.ed.deps.preview_run = |work| {
            preview::failed(work, "a sentence about the preview that is much too long for one line of a narrow pane")
        };
        s.open_editor(vec!["/v/a.mp4".into()], cx);
    });
    cx.run_until_parked();
    let (frame, note) = (at(cx, "preview-frame"), at(cx, "preview-note"));
    assert!(note.size.height > px(24.), "{note:?}");
    assert!(note.right() <= bare.right() && note.top() >= frame.bottom(), "{note:?} {frame:?}");
    assert!(frame.size.height < bare.size.height);
}

#[gpui::test]
fn compare_held_only_while_pressed(cx: &mut TestAppContext) {
    let (state, cx, _lang) = editor(cx, "preview-compare", 720., 520.);
    open(&state, cx, "/v/a.mp4");
    let held = |cx: &mut VisualTestContext| state.read_with(cx, |s, _| s.ed.compare);
    let middle = at(cx, "compare").center();
    cx.simulate_mouse_down(middle, MouseButton::Left, Modifiers::default());
    assert!(!held(cx), "nothing to compare without a picture");
    cx.simulate_mouse_up(middle, MouseButton::Left, Modifiers::default());
    for release in [middle, point(px(5.), px(5.))] {
        show(&state, cx, Some(frame()));
        cx.simulate_mouse_down(middle, MouseButton::Left, Modifiers::default());
        assert!(held(cx));
        cx.simulate_mouse_up(release, MouseButton::Left, Modifiers::default());
        assert!(!held(cx), "{release:?}");
    }
}

#[gpui::test]
fn a_reopened_pane_is_not_left_comparing(cx: &mut TestAppContext) {
    let (state, cx, _lang) = editor(cx, "preview-compare-reopen", 720., 520.);
    state.update(cx, |s, _| s.ed.compare = true);
    cx.update(|window, cx| {
        let shown = state.clone();
        cx.new(|cx| super::PreviewPane::new(shown, window, cx));
    });
    assert!(!state.read_with(cx, |s, _| s.ed.compare));
}

#[gpui::test]
fn a_picture_larger_than_the_pane_is_fitted_not_cropped(cx: &mut TestAppContext) {
    let (state, _, cx, _lang) = pane(cx, "preview-fit");
    let big = render_image(&Pixels { width: 640, height: 360, rgba: vec![0; 640 * 360 * 4] });
    show(&state, cx, Some(big));
    cx.simulate_resize(size(px(1200.), px(200.)));
    cx.run_until_parked();
    let (frame, picture) = (at(cx, "preview-frame"), at(cx, "preview-picture"));
    assert!(picture.top() >= frame.top() && picture.bottom() <= frame.bottom(), "{picture:?} in {frame:?}");
}
