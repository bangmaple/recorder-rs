use std::{cell::Cell, rc::Rc, sync::Arc};

// Items are named one by one: `use gpui::*` would shadow `#[test]`.
use gpui::{px, size, AppContext, HeadlessAppContext};
use gpui_component::Root;

use crate::shell::{self, Shell};

#[test]
fn shell_renders_offscreen() {
    let mut cx = HeadlessAppContext::with_platform(
        gpui_platform::current_platform(true).text_system(),
        Arc::new(()),
        gpui_platform::current_headless_renderer,
    );
    cx.update(gpui_component::init);
    let window = cx
        .open_window(size(px(720.), px(520.)), |window, cx| {
            let view = cx.new(|_| Shell::new("0.0.0"));
            cx.new(|cx| Root::new(view, window, cx))
        })
        .expect("headless window");
    cx.run_until_parked();

    // The screenshot is in device pixels; gpui's headless window renders at its own scale factor.
    let scale = cx
        .update_window(window.into(), |_, window, _| window.scale_factor())
        .expect("window");
    let image = cx.capture_screenshot(window.into()).expect("screenshot");
    assert_eq!(
        (image.width(), image.height()),
        ((720. * scale) as u32, (520. * scale) as u32)
    );
    let first = *image.get_pixel(0, 0);
    assert!(
        image.pixels().any(|p| *p != first),
        "the window is one flat colour: no text was drawn"
    );
}

/// Without a display server gpui falls back to a headless platform whose windows nobody can see.
#[test]
fn open_fails_on_a_headless_platform() {
    let failed = Rc::new(Cell::new(false));
    let seen = failed.clone();
    gpui_platform::headless().run(move |cx| {
        gpui_component::init(cx);
        let window = shell::open(cx);
        cx.spawn(async move |cx| {
            seen.set(window.await.is_err());
            cx.update(|cx| cx.quit());
        })
        .detach();
    });
    assert!(failed.get(), "open() reported success although no window can be shown");
}
