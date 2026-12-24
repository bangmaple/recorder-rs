use std::{
    cell::Cell,
    rc::Rc,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

// Items are named one by one: `use gpui::*` would shadow `#[test]`.
use gpui::{
    div, px, rgb, size, AnyWindowHandle, App, AppContext, AssetSource, Bounds, Context, Entity, FocusHandle,
    HeadlessAppContext, Hsla, InteractiveElement, IntoElement, Modifiers, ParentElement, Pixels, Point, Render,
    SharedString, Styled, Subscription, TestAppContext, VisualTestContext, Window,
};
use gpui_component::{searchable_list::SearchableVec, select::SelectEvent, ActiveTheme, IconName, IconNamed, Root};
use recorder::app::caps::Reasons;
use recorder::app::record::{
    testkit::{engine, no_persist},
    Ctx,
};
use recorder::app::screenshot::ShotSys;
use recorder::capture::{area::Monitor, RectPx};
use recorder::i18n::{font_for, Lang};
use recorder::platform::caps::{Capability, Support};
use recorder::settings::{Settings, UiMode};

use crate::{
    assets::{Assets, Icon},
    host::Sys,
    lang, lifecycle, nav,
    shell::{self, Shell},
    state::{AppState, Page},
    theme::{self, Tokens},
    widgets::{self, Choice, Opt},
};

#[path = "tests_record.rs"]
mod record;
#[path = "tests_state.rs"]
mod app_state;
#[path = "tests_win.rs"]
mod overlay_windows;
#[path = "tests_wire.rs"]
mod wiring;

/// Tests never touch the folders of an installed app.
pub(crate) fn app_names() {
    recorder::platform::paths::set_app_name("recorder-gpui-test");
}

/// A recorder that captures nothing and writes no settings.
pub fn test_ctx() -> Ctx {
    Ctx::with_engine(engine().0, no_persist)
}

fn fake_grab(r: RectPx) -> Result<Vec<u8>, String> {
    Ok(vec![90; r.w as usize * r.h as usize * 4])
}

/// Nothing here reaches the desktop: no grab, portal, clipboard or player.
struct NoNetwork;

impl recorder::update::Downloader for NoNetwork {
    fn fetch(
        &self,
        _: &str,
        _: u64,
        _: &std::path::Path,
        _: &std::sync::atomic::AtomicBool,
        _: &(dyn Fn(u64) + Sync),
    ) -> Result<String, recorder::update::UpdateError> {
        Err(recorder::update::UpdateError::Network("no network in tests".into()))
    }
}

fn fake_sys() -> Sys {
    Sys {
        shot: ShotSys {
            grab: fake_grab,
            settle: |_| {},
            portal: false,
            desktop: recorder::app::screenshot::desktop,
        },
        monitors: || {
            vec![Monitor {
                name: "one".into(),
                rect: RectPx { x: 0, y: 0, w: 64, h: 32 },
                handle: 1,
            }]
        },
        clipboard: |_| Ok(()),
        play: |_| Ok(()),
        notify: |_, _| {},
        minimize: |_| {},
        display: || Some((1920, 1080)),
        copy_file: |_| Ok(()),
        copy_text: |_| Ok(()),
        authorize: || Ok(()),
        portal_window: || false,
        state_dir: || None,
        camera: |_| {},
        preview: |_| {},
    }
}

/// A settings file of its own, not written yet.
pub(crate) fn temp_settings(tag: &str) -> std::path::PathBuf {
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
        let state = cx.new(|cx| AppState::new(temp_settings("headless"), None, yes, english_os, test_ctx(), cx));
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
    shell_window_sized(720., 520.)
}

fn shell_window_sized(width: f32, height: f32) -> (HeadlessAppContext, AnyWindowHandle, Fixture) {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let lang = lang_lock();
    app_names();
    let mut cx = HeadlessAppContext::with_platform(
        gpui_platform::current_platform(true).text_system(),
        Arc::new(Assets),
        gpui_platform::current_headless_renderer,
    );
    cx.update(gpui_component::init);
    let path = temp_settings(&format!(
        "shell-{}",
        N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
    ));
    std::fs::write(&path, r#"{"ui_mode":"advanced"}"#).expect("settings");
    let state = cx.update(|cx| cx.new(|cx| AppState::new(path.clone(), Some((1920, 1080)), yes, english_os, test_ctx(), cx)));
    let shown = state.clone();
    let window = cx
        .open_window(size(px(width), px(height)), |window, cx| {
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

/// No test opens a real dialog, touches the network or looks at the real model folder.
fn inert(s: &mut AppState, path: &std::path::Path) {
    s.sys = fake_sys();
    s.opener = |_| None;
    s.downloader = |_, _, _| Err("no network in tests".into());
    s.model_folder = path.with_file_name("models");
    s.ffmpeg.store = None; // never the real per-user folder
    s.ffmpeg.fetch = std::sync::Arc::new(NoNetwork);
    s.downloads.recheck(&s.model_folder);
    device_pages::inert(s);
    s.mic_deps = mic::inert();
    s.games.deps = Some(games_page::inert(&path.with_file_name("games")));
}

/// The shell in a test window that takes input.
struct Ui<'a> {
    cx: &'a mut VisualTestContext,
    fx: Fixture,
}

impl<'a> Ui<'a> {
    /// The full layout: the pages' tests are about it.
    fn new(cx: &'a mut TestAppContext, tag: &str, settings: Settings) -> Ui<'a> {
        Ui::saved_as(cx, tag, Some(Settings { ui_mode: UiMode::Advanced, ..settings }))
    }

    /// `None` leaves no settings file: a first run.
    fn saved_as(cx: &'a mut TestAppContext, tag: &str, settings: Option<Settings>) -> Ui<'a> {
        let lang = lang_lock();
        app_names();
        cx.update(gpui_component::init);
        let path = temp_settings(tag);
        if let Some(settings) = settings {
            settings.save(&path).expect("settings");
        }
        let state = cx.new(|cx| AppState::new(path.clone(), Some((1920, 1080)), yes, english_os, test_ctx(), cx));
        state.update(cx, |s, _| inert(s, &path));
        let shown = state.clone();
        let (_, cx) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| Shell::new(shown, window, cx));
            Root::new(view, window, cx)
        });
        cx.update(|window, _| window.activate_window());
        cx.simulate_resize(size(px(720.), px(520.)));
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

    /// Moves the pointer off, then over `target`, waits out the tooltip delay and looks for `tip`.
    fn hover_shows(&mut self, target: &'static str, tip: &'static str) -> bool {
        self.cx
            .simulate_mouse_move(gpui::point(px(1.), px(1.)), None, Modifiers::default());
        self.cx.run_until_parked();
        let at = self.at(target).center();
        self.cx.simulate_mouse_move(at, None, Modifiers::default());
        self.cx.executor().advance_clock(Duration::from_secs(1));
        self.cx.run_until_parked();
        self.cx.debug_bounds(tip).is_some()
    }

    fn saved(&self) -> Settings {
        Settings::load_with_report(&self.fx.path).0
    }

    /// Key down and up for each key: a focused control is activated on release.
    fn press(&mut self, keys: &'static str) {
        for key in keys.split_whitespace() {
            let keystroke = gpui::Keystroke::parse(key).expect("keystroke");
            self.cx.simulate_event(gpui::KeyDownEvent {
                keystroke: keystroke.clone(),
                is_held: false,
                prefer_character_input: false,
            });
            self.cx.simulate_event(gpui::KeyUpEvent { keystroke });
            self.cx.run_until_parked();
        }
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
    ui.cx.update(|_, cx| lifecycle::wire(&state, cx));
    ui.set(|s, _| s.controls.out_dir = "/tmp/typed".into());
    assert_eq!(ui.saved(), Settings { ui_mode: UiMode::Advanced, ..Settings::default() }, "nothing written yet");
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
        [0xfafafa, 0x171717, 0xf5f5f5, 0x171717, 0xfafafa, 0x666666, 0xdc2626, 0xdc2626].map(rgb)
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

pub(crate) fn lang_lock() -> MutexGuard<'static, ()> {
    LANG.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn yes(_: Capability) -> Support {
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
        if cfg!(target_os = "linux") {
            // a named variable CJK family renders Thin: the system UI font plus fallback renders Regular
            assert_eq!(family(&mut cx), default);
        } else if !font_for(l).is_empty() {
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

fn controls_of(ui: &mut Ui) -> (i32, i32) {
    ui.get(|s| (s.controls.record_mode, s.controls.audio_index))
}

#[gpui::test]
fn speaker_mic_toggles_map_to_audio_index(cx: &mut TestAppContext) {
    let mut ui = Ui::new(cx, "toggles", Settings::default());
    ui.set(|s, _| s.controls.audio_index = 1);
    for (button, index) in [("mic", 3), ("speaker", 2), ("mic", 0), ("speaker", 1)] {
        ui.click(button);
        assert_eq!(controls_of(&mut ui).1, index, "{button}");
    }
    assert_eq!(ui.saved().audio, recorder::settings::AudioSource::System);
}

#[gpui::test]
fn audio_toggles_locked_in_device_mode(cx: &mut TestAppContext) {
    let mut ui = Ui::new(cx, "device", Settings::default());
    ui.set(|s, _| (s.controls.audio_index, s.controls.record_mode) = (0, 3));
    ui.click("speaker");
    ui.click("mic");
    assert_eq!(controls_of(&mut ui).1, 0);
    ui.set(|s, _| s.controls.record_mode = 1);
    ui.click("speaker");
    assert_eq!(controls_of(&mut ui).1, 1);
}

#[gpui::test]
fn controls_disabled_while_busy_or_recording(cx: &mut TestAppContext) {
    let mut ui = Ui::new(cx, "busy", Settings::default());
    ui.set(|s, _| (s.recording, s.controls.audio_index) = (true, 1));
    for button in ["mic", "speaker", "webcam", "clicks", "text"] {
        let before = ui.get(|s| s.controls.clone());
        ui.click(button);
        assert!(ui.get(|s| s.controls == before), "{button} changed while recording");
    }
    ui.set(|s, _| (s.recording, s.busy) = (false, true));
    ui.click("mic");
    assert_eq!(controls_of(&mut ui).1, 1);
    ui.set(|s, _| s.busy = false);
    ui.click("mic");
    assert_eq!(controls_of(&mut ui).1, 3);
}

#[gpui::test]
fn screen_segment_restores_last_screen_mode(cx: &mut TestAppContext) {
    let mut ui = Ui::new(cx, "screen", Settings::default());
    for (last, from) in [(0, 5), (2, 4)] {
        ui.set(|s, _| (s.last_screen_mode, s.controls.record_mode) = (last, from));
        ui.click("seg-screen");
        assert_eq!(controls_of(&mut ui).0, last);
    }
}

#[gpui::test]
fn game_segment_opens_games_and_hdmi_saves_device_mode(cx: &mut TestAppContext) {
    let mut ui = Ui::new(cx, "segments", Settings::default());
    ui.click("seg-game");
    assert_eq!((controls_of(&mut ui).0, ui.get(|s| s.page)), (4, Page::Games));
    ui.click("seg-hdmi");
    assert_eq!(controls_of(&mut ui).0, 3);
    assert_eq!(ui.saved().record_mode, recorder::settings::RecordMode::Device);
    // the device dialog opened
    ui.press("escape");
    ui.click("seg-audio");
    assert_eq!(controls_of(&mut ui).0, 5);
}

#[gpui::test]
fn a_mode_with_a_reason_cannot_be_picked(cx: &mut TestAppContext) {
    let mut ui = Ui::new(cx, "reason", Settings::default());
    ui.set(|s, _| s.reasons = Reasons::new(no_devices));
    let before = controls_of(&mut ui).0;
    ui.click("seg-hdmi");
    ui.click("seg-game");
    assert_eq!((controls_of(&mut ui).0, ui.get(|s| s.page)), (before, Page::Home));
    ui.set(|s, cx| s.pick_mode(3, cx));
    assert_eq!(controls_of(&mut ui).0, before);
    assert!(ui.hover_shows("seg-hdmi", "hint"));
}

fn no_devices(c: Capability) -> Support {
    match c {
        Capability::DeviceCapture | Capability::GameLibrary => Support::No("Not on this system"),
        _ => Support::Yes,
    }
}

#[gpui::test]
fn locked_toggles_have_a_tooltip(cx: &mut TestAppContext) {
    let mut ui = Ui::new(cx, "tips", Settings::default());
    assert!(!ui.hover_shows("mic", "hint"), "an enabled toggle has no tooltip");
    ui.set(|s, _| s.recording = true);
    assert!(ui.hover_shows("mic", "hint"));
    ui.set(|s, _| (s.recording, s.controls.record_mode) = (false, 3));
    assert!(ui.hover_shows("speaker", "hint"));
}

#[gpui::test]
fn long_status_has_full_text_tooltip(cx: &mut TestAppContext) {
    let long: SharedString = "error text that keeps on going "
        .repeat(10)
        .chars()
        .take(300)
        .collect::<String>()
        .into();
    let mut ui = Ui::new(cx, "status", Settings::default());
    for (w, h) in [(720., 520.), (640., 480.)] {
        ui.cx.simulate_resize(size(px(w), px(h)));
        ui.set(|s, _| {
            (s.recording, s.area_link) = (false, false);
            s.summary = "Fullscreen · 3840×2160 · 60 fps · HEVC".into();
            s.status = "Ready — F12 to record".into();
        });
        assert_eq!(
            ui.at("status-row").size.height,
            px(40.),
            "short status keeps the compact row"
        );
        assert!(!ui.hover_shows("status", "status-hint"));

        ui.set(|s, _| {
            s.summary = "summary ".repeat(25);
            s.status = long.clone();
            s.recording = true;
        });
        let (row, text) = (ui.at("status-row"), ui.at("status"));
        assert!(
            row.size.height > px(40.) && row.size.height <= px(124.),
            "{w}x{h}: {row:?}"
        );
        assert!(text.bottom() <= row.bottom(), "{w}x{h}: {text:?} overflows {row:?}");
        assert!(text.size.width >= px(150.), "{w}x{h}: status squeezed to {text:?}");
        assert!(ui.hover_shows("status", "status-hint"), "{w}x{h}: no tooltip");
        let tip = ui.at("status-hint");
        assert!(
            tip.right() <= px(w) && tip.bottom() <= px(h) && tip.left() >= px(0.),
            "{w}x{h}: {tip:?}"
        );
    }
}

/// The notes a Windows recording without a GPU adds: the GDI one is last and must be readable without a tooltip.
#[gpui::test]
fn gdi_fallback_status_is_shown_in_full(cx: &mut TestAppContext) {
    let mut ui = Ui::new(cx, "status-gdi", Settings::default());
    ui.cx.simulate_resize(size(px(720.), px(520.)));
    ui.set(|s, _| {
        (s.recording, s.area_link) = (true, false);
        s.summary = "Fullscreen · 1920×1080 · 60 fps · HEVC".into();
        (s.elapsed, s.file_size) = ("00:00:29".into(), "1.1".into());
        s.status = format!(
            "Recording rec_2026-12-23_05-40-25.mp4 · ffmpeg · libx265 · 30 fps · software encoder — may drop frames at 4K · {} · {}",
            recorder::engine::ffmpeg::SOFTWARE_30_FPS,
            "Direct3D screen capture is not available: recording with GDI capture",
        )
        .into();
    });
    assert!(!ui.hover_shows("status", "status-hint"), "cut off: {:?}", ui.at("status"));
}

/// A layered window that was never shown gets WM_PAINT without end on Windows (a whole core at idle): the outline
/// becomes click-through and layered only when it is first shown.
#[gpui::test]
fn the_hidden_area_outline_is_not_layered_before_it_is_shown(cx: &mut TestAppContext) {
    use crate::win::{fake, outline, Call};
    let ui = Ui::new(cx, "outline-idle", Settings::default());
    fake::reset(false);
    ui.cx.update(|_, cx| outline::prepare(cx));
    ui.cx.run_until_parked();
    let calls = || fake::log().into_iter().map(|(_, c)| c).collect::<Vec<_>>();
    assert_eq!(calls(), [Call::Frame, Call::Exclude], "styled while hidden");
    fake::reset(false);
    let shown = outline::open(recorder::capture::RectPx { x: 10, y: 10, w: 100, h: 80 });
    ui.cx.run_until_parked();
    let got = calls();
    assert!(matches!(got[..], [Call::ExOutline, Call::Opaque, Call::Place(_), Call::ShowNoActivate]), "{got:?}");
    drop(shown);
}

#[gpui::test]
fn change_area_shows_in_area_mode_unless_locked(cx: &mut TestAppContext) {
    let mut ui = Ui::new(cx, "area", Settings::default());
    assert!(ui.cx.debug_bounds("change-area").is_none());
    ui.set(|s, cx| s.pick_mode(0, cx));
    assert!(ui.cx.debug_bounds("change-area").is_some());
    ui.set(|s, _| s.recording = true);
    assert!(ui.cx.debug_bounds("change-area").is_none());
}

#[path = "tests/agents.rs"]
mod agents;
mod audio_about;
mod finished;
mod setup;
mod simple;
mod workflow_edit;
mod general;
mod mic;
mod sweep;
mod transcript_model;
#[cfg(feature = "remote")]
#[path = "tests/remote.rs"]
mod remote;
mod video;
#[path = "tests/games.rs"]
mod games_page;
#[path = "tests/meetings.rs"]
mod meetings_page;
#[path = "tests/devices.rs"]
mod device_pages;
#[path = "tests/update.rs"]
mod update_page;
#[path = "tests/videos.rs"]
mod videos;
