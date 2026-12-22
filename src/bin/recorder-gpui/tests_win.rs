//! The overlay windows, with the Win32 calls recorded instead of made.

use std::{cell::Cell, rc::Rc, sync::Arc};

use gpui::{px, size, AnyWindowHandle, AppContext, Empty, HeadlessAppContext, IntoElement, Modifiers, Render, TestAppContext, VisualTestContext};
use recorder::app::indicator as app_indicator;
use recorder::capture::RectPx;
use recorder::i18n::Lang;
use recorder::meeting::MeetingApp;

use super::{act, app_names, lang_lock};
use crate::{
    assets::Assets,
    lang, theme,
    win::{self, fake, indicator, outline, Call},
};

struct Blank;
impl Render for Blank {
    fn render(&mut self, _: &mut gpui::Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
        Empty
    }
}

#[gpui::test]
fn closing_the_main_window_quits_with_a_hidden_window_open(cx: &mut TestAppContext) {
    let main = cx.add_window(|_, _| Blank);
    let open = cx.update(|cx| cx.open_window(win::options(None), |_, cx| cx.new(|_| Blank)));
    cx.run_until_parked();
    drop(open);
    // the test platform's quit does nothing, so the quit itself is injected
    let quits = Rc::new(Cell::new(0));
    let seen = quits.clone();
    cx.update(|cx| win::quit_with_main_window(main.window_id(), move |_| seen.set(seen.get() + 1), cx));
    let others: Vec<_> = cx.windows().into_iter().filter(|w| w.window_id() != main.window_id()).collect();
    assert_eq!(others.len(), 1, "the hidden window is open");
    VisualTestContext::from_window(others[0], cx).update(|window, _| window.remove_window());
    cx.run_until_parked();
    assert_eq!(quits.get(), 0, "another window's close does not quit");
    VisualTestContext::from_window(main.into(), cx).update(|window, _| window.remove_window());
    cx.run_until_parked();
    assert_eq!(quits.get(), 1);
}

/// Runs on the calls log: fresh, exclusion granted unless `refuse`.
fn native(refuse: bool) {
    fake::reset(refuse);
}

fn headless() -> HeadlessAppContext {
    let mut cx = HeadlessAppContext::with_platform(
        gpui_platform::current_platform(true).text_system(),
        Arc::new(Assets),
        gpui_platform::current_headless_renderer,
    );
    cx.update(gpui_component::init);
    cx
}

/// Light and dark, English and French.
fn looks(cx: &mut HeadlessAppContext, window: AnyWindowHandle, check: impl Fn(&mut HeadlessAppContext, bool)) {
    for l in [Lang::En, Lang::Fr] {
        for dark in [false, true] {
            act(cx, window, |cx| {
                lang::apply(l, cx);
                theme::apply(cx, dark);
            });
            check(cx, dark);
        }
    }
    act(cx, window, |cx| lang::apply(Lang::En, cx));
}

#[test]
fn strip_shows_text_elapsed_and_stop() {
    let _lang = lang_lock();
    app_names();
    let mut cx = headless();
    let window = cx
        .open_window(size(px(400.), px(40.)), |_, cx| cx.new(|_| indicator::Strip::new("Recording meeting (Google Meet)", "01:02:03")))
        .expect("window");
    cx.run_until_parked();
    looks(&mut cx, window.into(), |cx, dark| {
        let image = cx.capture_screenshot(window.into()).expect("screenshot");
        let first = *image.get_pixel(2, 2);
        assert!(image.pixels().any(|p| *p != first), "dark={dark}: blank strip");
    });
}

#[gpui::test]
fn strip_stop_calls_stop_once(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let stops = Rc::new(Cell::new(0));
    let n = stops.clone();
    let (strip, cx) = cx.add_window_view(|_, _| indicator::Strip::new("Recording meeting (Zoom)", "00:00:00"));
    strip.update(cx, |s, _| s.on_stop = Some(Rc::new(move || n.set(n.get() + 1))));
    cx.simulate_resize(size(px(400.), px(40.)));
    cx.run_until_parked();
    let b = cx.debug_bounds("strip-stop").expect("Stop is drawn");
    assert!(b.origin.x >= px(0.) && b.right() <= px(400.) && b.bottom() <= px(40.), "Stop is inside the strip: {b:?}");
    cx.simulate_click(b.center(), Modifiers::default());
    cx.run_until_parked();
    assert_eq!(stops.get(), 1);
}

#[gpui::test]
fn open_before_prepare_is_an_error(cx: &mut TestAppContext) {
    let _ = cx;
    app_indicator::use_opener(indicator::open);
    assert!(app_indicator::show(MeetingApp::Zoom, Box::new(|| {})).is_err(), "a meeting is refused without a strip");
    assert!(!app_indicator::is_shown());
}

#[gpui::test]
fn prepared_strip_is_excluded_before_it_is_shown(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    native(false);
    cx.update(indicator::prepare);
    cx.run_until_parked();
    app_indicator::use_opener(indicator::open);
    assert_eq!(app_indicator::show(MeetingApp::Zoom, Box::new(|| {})), Ok(true));
    cx.run_until_parked();
    let calls: Vec<Call> = fake::log().into_iter().map(|(_, c)| c).collect();
    // 400x40 at the fake 150 %
    let (w, h) = (600, 60);
    let x = (recorder::platform::primary_size().map_or(0, |s| s.0 as i32) - w).max(0) / 2;
    let placed = Call::Place(RectPx { x, y: 8, w, h });
    assert_eq!(calls, [Call::Frame, Call::ExStrip, Call::Exclude, placed, Call::ShowNoActivate]);
    assert_eq!(app_indicator::rect().map(|r| (r.left, r.top, r.right, r.bottom)), Some((x, 8, x + w, 8 + h)));
    app_indicator::hide();
    cx.run_until_parked();
    assert_eq!(fake::log().last().map(|c| c.1), Some(Call::Hide));
}

#[test]
fn outline_is_a_2px_frame_with_a_clear_middle() {
    let _lang = lang_lock();
    app_names();
    let mut cx = headless();
    let window = cx.open_window(size(px(640.), px(480.)), |_, cx| cx.new(|_| outline::Outline)).expect("window");
    cx.run_until_parked();
    // the headless renderer has no alpha: what an empty window shows is "nothing was painted"
    let empty = cx.open_window(size(px(640.), px(480.)), |_, cx| cx.new(|_| Blank)).expect("window");
    cx.run_until_parked();
    let clear = *cx.capture_screenshot(empty.into()).expect("screenshot").get_pixel(0, 0);
    for dark in [false, true] {
        act(&mut cx, window.into(), |cx| theme::apply(cx, dark));
        let image = cx.capture_screenshot(window.into()).expect("screenshot");
        let (w, h) = (image.width(), image.height());
        for at in [(0, 0), (w - 1, h - 1)] {
            assert_eq!(image.get_pixel(at.0, at.1).0, [0xdc, 0x26, 0x26, 0xff], "dark={dark} {at:?}");
        }
        assert_eq!(*image.get_pixel(w / 2, h / 2), clear, "the recorded area stays untouched");
    }
}

#[gpui::test]
fn outline_open_before_prepare_is_none(_: &mut TestAppContext) {
    assert!(outline::open(RectPx { x: 0, y: 0, w: 640, h: 360 }).is_none());
}

#[gpui::test]
fn outline_sits_just_outside_the_area_and_hides_on_drop(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    native(false);
    cx.update(outline::prepare);
    cx.run_until_parked();
    let (guard, excluded) = outline::open(RectPx { x: 100, y: 50, w: 640, h: 360 }).expect("prepared");
    cx.run_until_parked();
    assert!(excluded);
    let calls = |log: Vec<(isize, Call)>| log.into_iter().map(|(_, c)| c).collect::<Vec<_>>();
    let placed = Call::Place(RectPx { x: 98, y: 48, w: 644, h: 364 });
    assert_eq!(calls(fake::log()), [Call::Frame, Call::ExOutline, Call::Opaque, Call::Exclude, placed, Call::ShowNoActivate]);
    drop(guard);
    cx.run_until_parked();
    assert_eq!(calls(fake::log()).last(), Some(&Call::Hide));
}

#[gpui::test]
fn unexcluded_outline_is_never_queued_for_show(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    native(true);
    cx.update(outline::prepare);
    cx.run_until_parked();
    let (guard, excluded) = outline::open(RectPx { x: 100, y: 50, w: 640, h: 360 }).expect("prepared");
    assert!(!excluded);
    drop(guard);
    cx.run_until_parked();
    assert!(!fake::log().iter().any(|(_, c)| matches!(c, Call::ShowNoActivate | Call::Place(_))));
}
