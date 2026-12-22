// Items are named one by one: `use gpui::*` would shadow `#[test]`.
use std::path::Path;

use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext};
use recorder::editor::probe::MediaInfo;

use crate::{
    editor::tests::{at, editor, fakes},
    state::AppState,
};

/// a.mp4 is 10 s, b.mp4 20 s, c.mp4 30 s.
fn by_name(path: &Path) -> Result<MediaInfo, String> {
    let n = path.file_name().and_then(|n| n.to_str()).and_then(|n| n.bytes().next());
    let mut info = (fakes().read_clip)(path)?;
    info.duration_s = 10.0 * f64::from(n.map_or(1, |c| c.saturating_sub(b'a') + 1));
    Ok(info)
}

fn load(state: &Entity<AppState>, cx: &mut VisualTestContext, names: &[&str]) {
    state.update(cx, |s, cx| {
        s.ed.deps.read_clip = by_name;
        s.open_editor(names.iter().map(|n| format!("/v/{n}").into()).collect(), cx);
    });
    cx.run_until_parked();
}

fn press(cx: &mut VisualTestContext, selector: &'static str) {
    let middle = at(cx, selector).center();
    cx.simulate_click(middle, Modifiers::default());
    cx.run_until_parked();
}

fn clips(state: &Entity<AppState>, cx: &mut VisualTestContext) -> (Vec<String>, usize) {
    state.read_with(cx, |s, _| {
        let view = s.ed.editor.view().unwrap_or_else(|| panic!("no session"));
        let names = view.clips.iter().map(|(n, d)| format!("{n} {d}")).collect();
        (names, view.selected)
    })
}

#[gpui::test]
fn clip_strip_add_remove_reorder_select(cx: &mut TestAppContext) {
    let (state, cx, _lang) = editor(cx, "clips-all", 1400., 700.);
    load(&state, cx, &["a.mp4", "b.mp4", "c.mp4"]);
    assert_eq!(clips(&state, cx).0, ["a.mp4 0:10.0", "b.mp4 0:20.0", "c.mp4 0:30.0"]);
    press(cx, "clip-add");
    assert_eq!(clips(&state, cx).0.len(), 4, "the fake dialog picks b.mp4");
    press(cx, "clip-3-remove");
    assert_eq!(clips(&state, cx).0.len(), 3);
    press(cx, "clip-2");
    assert_eq!(clips(&state, cx).1, 2);
    press(cx, "clip-1-left");
    assert_eq!(clips(&state, cx).0, ["b.mp4 0:20.0", "a.mp4 0:10.0", "c.mp4 0:30.0"]);
    press(cx, "clip-1-right");
    assert_eq!(clips(&state, cx).0, ["b.mp4 0:20.0", "c.mp4 0:30.0", "a.mp4 0:10.0"]);
    let before = clips(&state, cx);
    press(cx, "clip-0-left");
    press(cx, "clip-2-right");
    assert_eq!(clips(&state, cx), before);
    press(cx, "clip-1-remove");
    press(cx, "clip-1-remove");
    assert_eq!(clips(&state, cx).0, ["b.mp4 0:20.0"]);
}

#[gpui::test]
fn disabled_x_on_the_only_clip_does_not_select(cx: &mut TestAppContext) {
    let (state, cx, _lang) = editor(cx, "clips-only", 720., 520.);
    load(&state, cx, &["a.mp4"]);
    // a select notifies the state: none must arrive
    let seen = std::rc::Rc::new(std::cell::Cell::new(0));
    let count = seen.clone();
    let _watch = cx.update(|_, cx| cx.observe(&state, move |_, _| count.set(count.get() + 1)));
    press(cx, "clip-0-remove");
    assert_eq!(seen.get(), 0, "the click reached the card");
    assert_eq!(clips(&state, cx).0.len(), 1);
}

#[gpui::test]
fn locked_strip_still_selects(cx: &mut TestAppContext) {
    let (state, cx, _lang) = editor(cx, "clips-locked", 1100., 600.);
    load(&state, cx, &["a.mp4", "b.mp4"]);
    state.update(cx, |s, cx| {
        s.ed.export.view.exporting = true;
        cx.notify();
    });
    cx.run_until_parked();
    press(cx, "clip-add");
    press(cx, "clip-0-remove");
    press(cx, "clip-0-right");
    assert_eq!(clips(&state, cx), (vec!["a.mp4 0:10.0".into(), "b.mp4 0:20.0".into()], 0));
    press(cx, "clip-1");
    assert_eq!(clips(&state, cx).1, 1);
}

#[gpui::test]
fn ten_clips_scroll_and_add_stays_visible(cx: &mut TestAppContext) {
    let (state, cx, _lang) = editor(cx, "clips-ten", 640., 480.);
    let names = ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j"].map(|n| format!("{n}.mp4"));
    load(&state, cx, &names.iter().map(String::as_str).collect::<Vec<_>>());
    let (strip, add) = (at(cx, "clip-scroll"), at(cx, "clip-add"));
    assert!(at(cx, "clip-9").left() > strip.right());
    assert!(add.left() >= strip.right() && add.right() <= at(cx, "editor-left").right(), "{add:?} {strip:?}");
    let first = at(cx, "clip-0");
    cx.simulate_event(gpui::ScrollEvent {
        position: strip.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(-5000.), gpui::px(0.))),
        ..Default::default()
    });
    cx.run_until_parked();
    assert!(at(cx, "clip-0").left() < first.left());
    assert!(at(cx, "clip-9").right() <= strip.right() + gpui::px(1.));
    assert_eq!(at(cx, "clip-add"), add);
}

#[gpui::test]
fn card_buttons_sit_at_the_slint_insets(cx: &mut TestAppContext) {
    let (state, cx, _lang) = editor(cx, "clips-insets", 1100., 720.);
    load(&state, cx, &["a.mp4", "b.mp4"]);
    let card = at(cx, "clip-0").right();
    let inset = |cx: &mut VisualTestContext, selector| card - at(cx, selector).right();
    assert_eq!(inset(cx, "clip-0-remove"), gpui::px(6.));
    assert_eq!(inset(cx, "clip-0-left"), gpui::px(32.));
    assert_eq!(inset(cx, "clip-0-right"), gpui::px(6.));
}
