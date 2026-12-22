// Items are named one by one: `use gpui::*` would shadow `#[test]`.
use gpui::{point, px, Entity, Modifiers, MouseButton, Pixels, Point, TestAppContext, VisualTestContext};

use super::{frac, hit, key, Key};
use crate::{
    editor::tests::{at, editor, open, parts},
    state::AppState,
};

#[test]
fn hit_prefers_the_nearer_edge() {
    // width 216 -> track 200
    assert_eq!(hit(58.0, 216.0, Some((0.25, 0.75)), false), 1);
    assert_eq!(hit(158.0, 216.0, Some((0.25, 0.75)), false), 2);
    assert_eq!(hit(108.0, 216.0, Some((0.25, 0.75)), false), 0);
    assert_eq!(hit(58.0, 216.0, Some((0.25, 0.75)), true), 0);
    assert_eq!(hit(58.0, 216.0, None, false), 0);
    assert_eq!((frac(0.0, 216.0), frac(108.0, 216.0), frac(500.0, 216.0)), (0.0, 0.5, 1.0));
}

#[test]
fn keys_map_like_the_slint_timeline() {
    assert_eq!(key("left", false, false), Some(Key::Step(-0.1)));
    assert_eq!(key("right", true, false), Some(Key::Step(1.0)));
    assert_eq!(key("home", false, false), Some(Key::Seek(0.0)));
    assert_eq!(key("end", false, false), Some(Key::Seek(1.0)));
    assert_eq!(key("s", true, false), Some(Key::Split));
    assert_eq!(key("delete", false, false), Some(Key::Remove));
    assert_eq!(key("backspace", false, false), Some(Key::Remove));
    assert_eq!(key("s", false, true), None);
    assert_eq!(key("x", false, false), None);
}

fn spot(cx: &mut VisualTestContext, f: f32) -> Point<Pixels> {
    let track = at(cx, "timeline");
    point(
        track.left() + px(8.) + (track.size.width - px(16.)) * f,
        track.top() + px(26.),
    )
}

fn down(cx: &mut VisualTestContext, f: f32) {
    let p = spot(cx, f);
    cx.simulate_mouse_down(p, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
}

fn moved(cx: &mut VisualTestContext, f: f32) {
    let p = spot(cx, f);
    cx.simulate_mouse_move(p, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
}

fn up(cx: &mut VisualTestContext, f: f32) {
    let p = spot(cx, f);
    cx.simulate_mouse_up(p, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
}

fn click(cx: &mut VisualTestContext, f: f32) {
    down(cx, f);
    up(cx, f);
}

fn keys(cx: &mut VisualTestContext, keys: &str) {
    cx.simulate_keystrokes(keys);
    cx.run_until_parked();
}

fn playhead(state: &Entity<AppState>, cx: &mut VisualTestContext) -> f32 {
    state.read_with(cx, |s, _| s.ed.editor.view().map_or(-1.0, |v| v.playhead))
}

fn segs(state: &Entity<AppState>, cx: &mut VisualTestContext) -> Vec<(f32, f32)> {
    state.read_with(cx, |s, _| s.ed.editor.view().map_or(Vec::new(), |v| v.segments))
}

fn near(a: f32, b: f32) {
    assert!((a - b).abs() < 0.01, "{a} want {b}");
}

macro_rules! timeline {
    ($state:ident, $cx:ident, $tag:literal) => {
        let ($state, $cx, _lang) = editor($cx, $tag, 720., 520.);
        open(&$state, $cx, "/v/a.mp4");
    };
}

#[gpui::test]
fn timeline_click_seeks_and_split_makes_two_blocks(cx: &mut TestAppContext) {
    timeline!(state, cx, "tl-click");
    // a hair past 4 s: the readout truncates
    click(cx, 0.401);
    near(playhead(&state, cx), 0.4);
    state.read_with(cx, |s, _| {
        assert_eq!(s.ed.editor.view().map(|v| v.playhead_text), Some("0:04.0".into()));
        assert!(!s.ed.scrubbing);
    });
    keys(cx, "s");
    let parts = segs(&state, cx);
    assert_eq!(parts.len(), 2);
    near(parts[0].1, 0.4);
    near(parts[1].0, 0.4);
}

#[gpui::test]
fn trim_handle_drag_changes_segment(cx: &mut TestAppContext) {
    timeline!(state, cx, "tl-trim");
    click(cx, 0.4);
    keys(cx, "s");
    // playhead sits on the cut: the part to its right carries the handles
    down(cx, 0.4);
    moved(cx, 0.45);
    moved(cx, 0.5);
    up(cx, 0.5);
    near(segs(&state, cx)[1].0, 0.5);
    near(segs(&state, cx)[0].1, 0.4);
    // the playhead followed the handle: now the end handle of the same part
    down(cx, 1.0);
    moved(cx, 0.95);
    moved(cx, 0.9);
    up(cx, 0.9);
    near(segs(&state, cx)[1].1, 0.9);
    // a press away from both handles seeks instead
    down(cx, 0.2);
    moved(cx, 0.25);
    up(cx, 0.25);
    near(playhead(&state, cx), 0.25);
    near(segs(&state, cx)[1].0, 0.5);
}

#[gpui::test]
fn dragging_a_handle_past_the_playhead_keeps_the_handles(cx: &mut TestAppContext) {
    timeline!(state, cx, "tl-past");
    // playhead at 0: the start handle goes right in steps
    down(cx, 0.0);
    for f in [0.1, 0.3, 0.55, 0.8] {
        moved(cx, f);
        near(segs(&state, cx)[0].0, f);
    }
    up(cx, 0.8);
    assert_eq!(parts(&state, cx), 1);
    // the end handle, symmetric
    click(cx, 1.0);
    down(cx, 1.0);
    for f in [0.95, 0.9, 0.85] {
        moved(cx, f);
        near(segs(&state, cx)[0].1, f);
    }
    up(cx, 0.85);
}

#[gpui::test]
fn a_press_that_moves_on_the_timeline_is_a_scrub_that_ends_with_the_release(cx: &mut TestAppContext) {
    timeline!(state, cx, "tl-scrub");
    let flags = |cx: &mut VisualTestContext| state.read_with(cx, |s, _| (s.ed.scrubbing, s.ed.preview.ticking()));
    down(cx, 0.2);
    assert_eq!(flags(cx), (false, false), "a press alone is not a scrub");
    moved(cx, 0.3);
    moved(cx, 0.4);
    assert_eq!(flags(cx), (true, true), "the frame waits while the drag goes on");
    // released outside the window
    cx.simulate_mouse_up(point(px(-50.), px(-50.)), MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    assert_eq!(flags(cx), (false, false), "the release loads the last frame");
    near(playhead(&state, cx), 0.4);
    moved(cx, 0.7);
    near(playhead(&state, cx), 0.4);
}

#[gpui::test]
fn keyboard_s_splits_delete_removes_arrows_seek(cx: &mut TestAppContext) {
    timeline!(state, cx, "tl-keys");
    keys(cx, "s");
    assert_eq!(parts(&state, cx), 1, "no keys before the timeline has focus");
    click(cx, 0.5);
    keys(cx, "s");
    assert_eq!(parts(&state, cx), 2);
    keys(cx, "shift-right");
    near(playhead(&state, cx), 0.6);
    keys(cx, "shift-s");
    assert_eq!(parts(&state, cx), 3, "capital S too");
    keys(cx, "right");
    near(playhead(&state, cx), 0.61);
    keys(cx, "left");
    near(playhead(&state, cx), 0.6);
    keys(cx, "shift-left");
    near(playhead(&state, cx), 0.5);
    keys(cx, "home");
    near(playhead(&state, cx), 0.0);
    keys(cx, "end");
    near(playhead(&state, cx), 1.0);
    keys(cx, "delete");
    assert_eq!(parts(&state, cx), 2);
    keys(cx, "backspace");
    assert_eq!(parts(&state, cx), 2, "the playhead is in a gap");
    click(cx, 0.25);
    keys(cx, "backspace");
    assert_eq!(parts(&state, cx), 1);
    keys(cx, "home delete x ctrl-s");
    assert_eq!(parts(&state, cx), 1, "the last part stays");
}

#[gpui::test]
fn remove_segment_shows_gap_and_updates_duration_text(cx: &mut TestAppContext) {
    timeline!(state, cx, "tl-gap");
    for f in [0.301, 0.6] {
        click(cx, f);
        keys(cx, "s");
    }
    click(cx, 0.45);
    keys(cx, "delete");
    let left = segs(&state, cx);
    assert_eq!(left.len(), 2);
    near(left[0].1, 0.3);
    near(left[1].0, 0.6);
    state.read_with(cx, |s, _| {
        assert_eq!(s.ed.editor.view().map(|v| v.duration_text), Some("0:07.0".into()));
    });
}

#[gpui::test]
fn an_export_locks_cuts_and_handles_but_not_seeking(cx: &mut TestAppContext) {
    timeline!(state, cx, "tl-locked");
    click(cx, 0.5);
    keys(cx, "s");
    state.update(cx, |s, cx| {
        s.ed.export.view.exporting = true;
        cx.notify();
    });
    cx.run_until_parked();
    keys(cx, "delete");
    click(cx, 0.75);
    keys(cx, "s");
    assert_eq!(parts(&state, cx), 2);
    near(playhead(&state, cx), 0.75);
    // where the start handle would be
    down(cx, 0.5);
    moved(cx, 0.6);
    up(cx, 0.6);
    near(segs(&state, cx)[1].0, 0.5);
    near(playhead(&state, cx), 0.6);
}

