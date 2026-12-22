use std::{
    cell::Cell,
    rc::Rc,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

// Items are named one by one: `use gpui::*` would shadow `#[test]`.
use gpui::{
    div, px, rgb, size, AnyWindowHandle, App, AppContext, AssetSource, Bounds, Context, Entity, FocusHandle,
    HeadlessAppContext, Hsla, InteractiveElement, IntoElement, Modifiers, ParentElement, Pixels, Point, Render, Styled,
    Subscription, TestAppContext, VisualTestContext, Window,
};
use gpui_component::{searchable_list::SearchableVec, select::SelectEvent, ActiveTheme, IconName, IconNamed, Root};
use recorder::i18n::{font_for, Lang};
use recorder::platform::caps::{Capability, Support};
use recorder::settings::Settings;

use crate::{
    assets::{Assets, Icon},
    lang, nav,
    shell::{self, Shell},
    state::{self, AppState, Page},
    theme::{self, Tokens},
    widgets::{self, Choice, Opt},
};

#[path = "tests_state.rs"]
mod app_state;

/// Tests never touch the folders of an installed app.
fn app_names() {
    recorder::platform::paths::set_app_name("recorder-gpui-test");
}

/// A settings file of its own, not written yet.
fn temp_settings(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("recorder-gpui-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("settings.json")
}

#[test]
fn shell_renders_offscreen() {
    let (mut cx, window, _ui) = shell_window();
    // The screenshot is in device pixels; gpui's headless window renders at its own scale factor.
    let scale = cx
        .update_window(window, |_, window, _| window.scale_factor())
        .expect("window");
    let image = cx.capture_screenshot(window).expect("screenshot");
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

#[test]
fn shell_renders_light_and_dark() {
    let (mut cx, window, _ui) = shell_window();
    for (dark, ok) in [(false, 190.0..256.0), (true, 0.0..60.0)] {
        act(&mut cx, window, |cx| theme::apply(cx, dark));
        let image = cx.capture_screenshot(window).expect("screenshot");
        let luma: f64 = image
            .pixels()
            .map(|p| 0.299 * p[0] as f64 + 0.587 * p[1] as f64 + 0.114 * p[2] as f64)
            .sum::<f64>()
            / (image.width() * image.height()) as f64;
        assert!(ok.contains(&luma), "dark={dark} mean luma {luma}");
    }
}

/// Without a display server gpui falls back to a headless platform whose windows nobody can see.
#[test]
fn open_fails_on_a_headless_platform() {
    let _lang = lang_lock();
    let failed = Rc::new(Cell::new(false));
    let seen = failed.clone();
    gpui_platform::headless().run(move |cx| {
        gpui_component::init(cx);
        app_names();
        let state = cx.new(|cx| {
            AppState::new(temp_settings("headless"), None, yes, english_os, cx)
        });
        let window = shell::open(state, cx);
        cx.spawn(async move |cx| {
            seen.set(window.await.is_err());
            cx.update(|cx| cx.quit());
        })
        .detach();
    });
    assert!(failed.get(), "open() reported success although no window can be shown");
}

/// What a shell test holds: the state behind the window, its settings file, and the process-wide language.
struct Fixture {
    state: Entity<AppState>,
    path: std::path::PathBuf,
    _lang: MutexGuard<'static, ()>,
}

/// A 720x520 headless window showing the shell.
fn shell_window() -> (HeadlessAppContext, AnyWindowHandle, Fixture) {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let lang = lang_lock();
    app_names();
    let mut cx = HeadlessAppContext::with_platform(
        gpui_platform::current_platform(true).text_system(),
        Arc::new(Assets),
        gpui_platform::current_headless_renderer,
    );
    cx.update(gpui_component::init);
    let path = temp_settings(&format!("shell-{}", N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)));
    let state = cx.update(|cx| cx.new(|cx| AppState::new(path.clone(), Some((1920, 1080)), yes, english_os, cx)));
    let shown = state.clone();
    let window = cx
        .open_window(size(px(720.), px(520.)), |window, cx| {
            let view = cx.new(|cx| Shell::new(shown, window, cx));
            cx.new(|cx| Root::new(view, window, cx))
        })
        .expect("headless window");
    cx.run_until_parked();
    (
        cx,
        window.into(),
        Fixture {
            state,
            path,
            _lang: lang,
        },
    )
}

/// The shell in a test window that takes input.
struct Ui<'a> {
    cx: &'a mut VisualTestContext,
    fx: Fixture,
}

impl<'a> Ui<'a> {
    fn new(cx: &'a mut TestAppContext, tag: &str, settings: Settings) -> Ui<'a> {
        let lang = lang_lock();
        app_names();
        cx.update(gpui_component::init);
        let path = temp_settings(tag);
        if settings != Settings::default() {
            settings.save_if_changed(&path, &mut Settings::default()).expect("settings");
        }
        let state = cx.new(|cx| AppState::new(path.clone(), Some((1920, 1080)), yes, english_os, cx));
        let shown = state.clone();
        let (_, cx) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| Shell::new(shown, window, cx));
            Root::new(view, window, cx)
        });
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        Ui {
            cx,
            fx: Fixture {
                state,
                path,
                _lang: lang,
            },
        }
    }

    #[track_caller]
    fn at(&mut self, selector: &'static str) -> Bounds<Pixels> {
        self.cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} is not drawn"))
    }

    fn click(&mut self, selector: &'static str) {
        let at = self.at(selector).center();
        self.cx.simulate_click(at, Modifiers::default());
        self.cx.run_until_parked();
    }

    fn set<R>(&mut self, f: impl FnOnce(&mut AppState, &mut Context<AppState>) -> R) -> R {
        let result = self.fx.state.update(self.cx, |s, cx| {
            cx.notify();
            f(s, cx)
        });
        self.cx.run_until_parked();
        result
    }

    fn get<R>(&mut self, f: impl FnOnce(&AppState) -> R) -> R {
        self.fx.state.read_with(self.cx, |s, _| f(s))
    }

    fn saved(&self) -> Settings {
        Settings::load_with_report(&self.fx.path).0
    }
}

#[gpui::test]
fn nine_nav_rows_in_order_and_a_click_opens_the_page(cx: &mut TestAppContext) {
    let mut ui = Ui::new(cx, "nav", Settings::default());
    let mut last = px(0.);
    for (name, ..) in nav::NAV {
        let y = ui.at(Box::leak(format!("nav-{name}").into_boxed_str())).origin.y;
        assert!(y > last, "{name} is out of order");
        last = y;
    }
    ui.click("nav-General");
    assert_eq!(ui.get(|s| s.page), Page::General);
    ui.set(|s, _| s.busy = true);
    ui.click("nav-Video");
    assert_eq!(ui.get(|s| s.page), Page::General);
    ui.set(|s, _| (s.busy, s.recording) = (false, true));
    ui.click("nav-Video");
    assert_eq!(ui.get(|s| s.page), Page::Video);
}

#[gpui::test]
fn quitting_saves_an_uncommitted_folder(cx: &mut TestAppContext) {
    let mut ui = Ui::new(cx, "quit", Settings::default());
    let state = ui.fx.state.clone();
    ui.cx.update(|_, cx| state::save_on_quit(&state, cx));
    ui.set(|s, _| s.controls.out_dir = "/tmp/typed".into());
    assert!(!ui.fx.path.exists());
    ui.cx.quit();
    assert_eq!(ui.saved().output_dir, std::path::PathBuf::from("/tmp/typed"));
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
        [
            t.background,
            t.foreground,
            t.card,
            t.primary,
            t.primary_foreground,
            t.muted_foreground,
            t.destructive,
            t.rec,
        ]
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
    let (mut cx, window, _ui) = shell_window();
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
    let (mut cx, window, _ui) = shell_window();
    act(&mut cx, window, |cx| theme::apply(cx, false));
    assert_eq!(top_left(&mut cx, window), [0xfa; 3]);
    act(&mut cx, window, |cx| theme::apply(cx, true));
    assert_eq!(top_left(&mut cx, window), [0x0a; 3]);
}

/// The headless window reports a light appearance; gpui's test window cannot signal a later change.
#[test]
fn following_a_window_takes_its_appearance() {
    let (mut cx, window, _ui) = shell_window();
    act(&mut cx, window, |cx| theme::apply(cx, true));
    cx.update_window(window, |_, window, cx| theme::follow(window, cx))
        .expect("window");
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
        let bytes = Assets
            .load(&path)
            .expect("load")
            .unwrap_or_else(|| panic!("no asset {path}"));
        assert!(!bytes.is_empty(), "{path} is empty");
    }
    assert!(Assets.load("icons/no-such.svg").expect("load").is_none());
    assert_eq!(
        Assets
            .list("icons/")
            .expect("list")
            .iter()
            .filter(|p| *p == "icons/mic.svg")
            .count(),
        1
    );
}

#[test]
fn surface_and_rec_tokens() {
    assert_eq!(theme::tokens(false).surface_2.a, 0.08);
    assert_eq!(
        theme::tokens(true).surface_2,
        gpui::Rgba {
            r: 1.,
            g: 1.,
            b: 1.,
            a: 0.08
        }
    );
    assert_eq!(theme::tokens(true).rec, rgb(0xdc2626));
}

/// The UI language is process-wide.
static LANG: Mutex<()> = Mutex::new(());

fn lang_lock() -> MutexGuard<'static, ()> {
    LANG.lock().unwrap_or_else(|e| e.into_inner())
}

fn yes(_: Capability) -> Support {
    Support::Yes
}

fn english_os() -> Vec<String> {
    vec!["en-US".into()]
}

#[test]
fn language_switch_sets_the_cjk_font() {
    let (mut cx, window, _ui) = shell_window();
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

/// What a page does with the widgets: keep the value, ignore picks while locked, take the focus on lock.
struct Harness {
    choice: Choice,
    index: usize,
    on: bool,
    locked: bool,
    disabled: bool,
    root: FocusHandle,
    picks: Vec<usize>,
    toggles: Vec<bool>,
    _confirm: Subscription,
}

fn labels(texts: [&str; 3]) -> Vec<gpui::SharedString> {
    texts.iter().map(|t| gpui::SharedString::from(t.to_string())).collect()
}

impl Harness {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let choice = Choice::new(labels(["a", "b", "c"]), 0, window, cx);
        let confirm = cx.subscribe_in(
            &choice.state,
            window,
            |this, _, event: &SelectEvent<SearchableVec<Opt>>, _, cx| {
                let SelectEvent::Confirm(Some(index)) = event else {
                    return;
                };
                if !this.locked && *index != this.index {
                    this.index = *index;
                    this.picks.push(*index);
                    cx.notify();
                }
            },
        );
        Harness {
            choice,
            index: 0,
            on: false,
            locked: false,
            disabled: false,
            root: cx.focus_handle(),
            picks: Vec::new(),
            toggles: Vec::new(),
            _confirm: confirm,
        }
    }
}

impl Render for Harness {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity();
        div()
            .track_focus(&self.root)
            .size_full()
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(widgets::page_title("Title"))
            .child(widgets::setting_row(
                "Choice",
                widgets::hinted(
                    "choice",
                    self.locked.then(|| "Locked while recording".into()),
                    self.choice.render(self.locked),
                ),
            ))
            .child(widgets::hinted(
                "switch",
                None,
                widgets::toggle("toggle", self.on, self.disabled, move |on, _, cx| {
                    let on = *on;
                    this.update(cx, |this, cx| {
                        this.on = on;
                        this.toggles.push(on);
                        cx.notify();
                    })
                }),
            ))
    }
}

struct Widgets<'a> {
    cx: &'a mut VisualTestContext,
    view: Entity<Harness>,
}

impl<'a> Widgets<'a> {
    fn new(cx: &'a mut TestAppContext) -> Widgets<'a> {
        cx.update(gpui_component::init);
        let mut view = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            let harness = cx.new(|cx| Harness::new(window, cx));
            view = Some(harness.clone());
            Root::new(harness, window, cx)
        });
        // focus listeners (an open menu closing on blur) only fire in an active window
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        Widgets {
            cx,
            view: view.expect("view"),
        }
    }

    fn bounds_center(&mut self, selector: &'static str) -> Option<Point<Pixels>> {
        self.cx.debug_bounds(selector).map(|b| b.center())
    }

    fn click(&mut self, at: Point<Pixels>) {
        self.cx.simulate_click(at, Modifiers::default());
        self.cx.run_until_parked();
    }

    fn keys(&mut self, keys: &str) {
        self.cx.simulate_keystrokes(keys);
        self.cx.run_until_parked();
    }

    /// Space down and up: a focused control is activated on release, which `keys` never sends.
    fn space(&mut self) {
        let keystroke = gpui::Keystroke::parse("space").expect("keystroke");
        self.cx.simulate_event(gpui::KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        self.cx.simulate_event(gpui::KeyUpEvent { keystroke });
        self.cx.run_until_parked();
    }

    fn set<R>(&mut self, f: impl FnOnce(&mut Harness, &mut Window, &mut Context<Harness>) -> R) -> R {
        let view = self.view.clone();
        let result = self.cx.update(|window, cx| {
            view.update(cx, |this, cx| {
                cx.notify();
                f(this, window, cx)
            })
        });
        self.cx.run_until_parked();
        result
    }

    fn picks(&mut self) -> Vec<usize> {
        self.set(|h, _, _| h.picks.clone())
    }

    fn toggles(&mut self) -> Vec<bool> {
        self.set(|h, _, _| h.toggles.clone())
    }

    /// The page's side of locking: take the focus, so an open menu closes.
    fn lock(&mut self) {
        self.set(|h, window, cx| {
            h.locked = true;
            h.root.focus(window, cx);
        });
    }
}

#[gpui::test]
fn programmatic_changes_call_nothing(cx: &mut TestAppContext) {
    let mut page = Widgets::new(cx);
    page.set(|h, window, cx| {
        h.on = true;
        h.index = 2;
        h.choice.sync(labels(["a", "b", "c"]), 2, window, cx);
    });
    page.set(|h, window, cx| h.choice.sync(labels(["x", "y", "z"]), 1, window, cx));
    let shown = page.set(|h, _, cx| h.choice.state.read(cx).selected_value().copied());
    assert_eq!(shown, Some(1));
    assert_eq!((page.picks(), page.toggles()), (vec![], vec![]));
}

#[gpui::test]
fn picking_calls_once_and_the_current_value_calls_nothing(cx: &mut TestAppContext) {
    let mut page = Widgets::new(cx);
    let trigger = page.bounds_center("choice").expect("trigger");
    page.click(trigger);
    page.keys("down enter");
    assert_eq!(page.picks(), [1]);
    page.click(trigger);
    page.keys("enter");
    assert_eq!(page.picks(), [1]);
    page.click(trigger);
    let row = page.bounds_center("row-1").expect("open menu");
    page.click(row);
    assert_eq!(page.picks(), [1]);
}

#[gpui::test]
fn a_menu_open_at_lock_time_commits_nothing(cx: &mut TestAppContext) {
    let mut page = Widgets::new(cx);
    let trigger = page.bounds_center("choice").expect("trigger");
    page.click(trigger);
    let row = page.bounds_center("row-1").expect("open menu");
    page.lock();
    // The menu closes from a focus listener, which runs after the frame it changes; a real window draws the next
    // frame by itself, the test window only when something else dirties it.
    page.set(|_, _, _| ());
    assert_eq!(page.bounds_center("row-1"), None, "the menu stayed open");
    page.keys("down enter");
    page.click(row);
    assert_eq!(
        page.set(|h, _, cx| (h.index, h.choice.state.read(cx).selected_value().copied())),
        (0, Some(0))
    );
    assert_eq!(page.picks(), Vec::<usize>::new());
}

#[gpui::test]
fn a_disabled_switch_ignores_click_and_space(cx: &mut TestAppContext) {
    let mut page = Widgets::new(cx);
    let switch = page.bounds_center("switch").expect("switch");
    page.click(switch);
    // from the page's root, Tab goes to the Select and then to the switch
    page.set(|h, window, cx| h.root.focus(window, cx));
    page.keys("tab tab");
    page.space();
    assert_eq!(page.toggles(), [true, false], "space does not reach the enabled switch");
    page.set(|h, _, _| h.disabled = true);
    page.click(switch);
    page.space();
    assert_eq!(page.toggles(), [true, false]);
}

#[gpui::test]
fn choice_trigger_is_36px_tall(cx: &mut TestAppContext) {
    let page = Widgets::new(cx);
    let bounds = page.cx.debug_bounds("choice").expect("choice");
    assert_eq!(bounds.size.height, px(36.));
}

#[gpui::test]
fn hint_box_hugs_the_control(cx: &mut TestAppContext) {
    let mut page = Widgets::new(cx);
    page.lock();
    let choice = page.cx.debug_bounds("choice").expect("choice");
    let frame = page.cx.debug_bounds("choice-box").expect("choice-box");
    // the hint's box hugs the control, so its hover area stops at the control's edge
    assert_eq!(frame.size.width, choice.size.width);
    assert_eq!(frame.size.height, choice.size.height);
}

#[gpui::test]
fn a_locked_control_shows_its_hint_on_hover(cx: &mut TestAppContext) {
    let mut page = Widgets::new(cx);
    page.lock();
    let trigger = page.bounds_center("choice").expect("trigger");
    assert_eq!(page.bounds_center("hint"), None);
    page.cx.simulate_mouse_move(trigger, None, Modifiers::default());
    page.cx.executor().advance_clock(Duration::from_secs(1));
    page.cx.run_until_parked();
    assert!(page.bounds_center("hint").is_some(), "no hint");
}
