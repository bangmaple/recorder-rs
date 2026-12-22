use std::{
    cell::Cell,
    rc::Rc,
    sync::{Arc, Mutex},
};

// Items are named one by one: `use gpui::*` would shadow `#[test]`.
use gpui::{px, rgb, size, AnyWindowHandle, App, AppContext, AssetSource, HeadlessAppContext, Hsla};
use gpui_component::{ActiveTheme, IconName, IconNamed, Root};
use recorder::i18n::{font_for, Lang};

use crate::{
    assets::{Assets, Icon},
    lang,
    shell::{self, Shell},
    theme::{self, Tokens},
};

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

/// A 720x520 headless window showing the shell.
fn shell_window() -> (HeadlessAppContext, AnyWindowHandle) {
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
    (cx, window.into())
}

/// Runs `f` and then its effects (redraws, deferred work), which `HeadlessAppContext::update` alone leaves queued.
fn act(cx: &mut HeadlessAppContext, window: AnyWindowHandle, f: impl FnOnce(&mut App)) {
    cx.update_window(window, |_, _, cx| f(cx)).expect("window");
    cx.run_until_parked();
}

fn top_left(cx: &mut HeadlessAppContext, window: AnyWindowHandle) -> [u8; 3] {
    let p = cx.capture_screenshot(window).expect("screenshot").get_pixel(0, 0).0;
    [p[0], p[1], p[2]]
}

#[test]
fn tokens_match_the_slint_palette() {
    let all = |t: Tokens| {
        [t.background, t.foreground, t.card, t.primary, t.primary_foreground, t.muted_foreground, t.destructive, t.rec]
    };
    assert_eq!(
        all(theme::tokens(false)),
        [0xfafafa, 0x171717, 0xf5f5f5, 0x171717, 0xfafafa, 0x737373, 0xdc2626, 0xdc2626].map(rgb)
    );
    assert_eq!(
        all(theme::tokens(true)),
        [0x0a0a0a, 0xfafafa, 0x171717, 0xe5e5e5, 0x171717, 0xa1a1a1, 0xff6467, 0xdc2626].map(rgb)
    );
}

#[test]
fn apply_sets_the_component_colours() {
    let (mut cx, window) = shell_window();
    for dark in [true, false] {
        act(&mut cx, window, |cx| theme::apply(cx, dark));
        let t = theme::tokens(dark);
        cx.update(|cx| {
            let c = cx.theme();
            assert_eq!(c.mode.is_dark(), dark);
            for (got, want) in [
                (c.background, t.background),
                (c.foreground, t.foreground),
                (c.group_box, t.card),
                (c.primary, t.primary),
                (c.primary_foreground, t.primary_foreground),
                (c.button_primary, t.primary),
                (c.button_primary_foreground, t.primary_foreground),
                (c.muted_foreground, t.muted_foreground),
                (c.danger, t.destructive),
            ] {
                assert_eq!(got, Hsla::from(want), "dark={dark}");
            }
        });
    }
}

#[test]
fn switching_to_dark_repaints() {
    let (mut cx, window) = shell_window();
    act(&mut cx, window, |cx| theme::apply(cx, false));
    assert_eq!(top_left(&mut cx, window), [0xfa; 3]);
    act(&mut cx, window, |cx| theme::apply(cx, true));
    assert_eq!(top_left(&mut cx, window), [0x0a; 3]);
}

/// The headless window reports a light appearance; gpui's test window cannot signal a later change.
#[test]
fn following_a_window_takes_its_appearance() {
    let (mut cx, window) = shell_window();
    act(&mut cx, window, |cx| theme::apply(cx, true));
    cx.update_window(window, |_, window, cx| theme::follow(window, cx)).expect("window");
    cx.run_until_parked();
    assert_eq!(top_left(&mut cx, window), [0xfa; 3]);
}

#[test]
fn every_icon_and_component_icon_loads() {
    // the names gpui-component's widgets ask for; the crate is built without its own icons
    let component = [
        IconName::ChevronDown,
        IconName::ChevronRight,
        IconName::Check,
        IconName::Eye,
        IconName::EyeOff,
        IconName::Inbox,
        IconName::Close,
        IconName::WindowClose,
        IconName::WindowMaximize,
        IconName::WindowMinimize,
        IconName::WindowRestore,
    ]
    .map(IconNamed::path);
    let paths = Icon::ALL.iter().map(|icon| icon.path().into()).chain(component);
    for path in paths {
        let bytes = Assets.load(&path).expect("load").unwrap_or_else(|| panic!("no asset {path}"));
        assert!(!bytes.is_empty(), "{path} is empty");
    }
    assert!(Assets.load("icons/no-such.svg").expect("load").is_none());
    assert_eq!(Assets.list("icons/").expect("list").iter().filter(|p| *p == "icons/mic.svg").count(), 1);
}

#[test]
fn surface_and_rec_tokens() {
    assert_eq!(theme::tokens(false).surface_2.a, 0.08);
    assert_eq!(theme::tokens(true).surface_2, gpui::Rgba { r: 1., g: 1., b: 1., a: 0.08 });
    assert_eq!(theme::tokens(true).rec, rgb(0xdc2626));
}

/// The UI language is process-wide.
static LANG: Mutex<()> = Mutex::new(());

#[test]
fn language_switch_sets_the_cjk_font() {
    let _lock = LANG.lock().unwrap_or_else(|e| e.into_inner());
    let (mut cx, window) = shell_window();
    let family = |cx: &mut HeadlessAppContext| cx.update(|cx| cx.theme().font_family.to_string());
    let default = family(&mut cx);
    for l in [Lang::Ja, Lang::ZhCn] {
        act(&mut cx, window, |cx| lang::apply(l, cx));
        assert_eq!(recorder::i18n::lang(), l);
        if !font_for(l).is_empty() {
            assert_eq!(family(&mut cx), font_for(l));
            // a theme switch reloads gpui-component's theme; the language's font must survive it
            act(&mut cx, window, |cx| theme::apply(cx, true));
            assert_eq!(family(&mut cx), font_for(l));
        }
    }
    // back to a language without a font of its own: the default family returns
    act(&mut cx, window, |cx| lang::apply(Lang::En, cx));
    assert_eq!(recorder::i18n::lang(), Lang::En);
    assert_eq!(family(&mut cx), default);
}
