//! The area selector (`ui/area-select.slint` `AreaSelectWindow`): one dimmed, capture-excluded window per monitor. The
//! selection and its keys are `recorder::app::area_select::Selection`.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use gpui::{
    div, px, rgba, AnyWindowHandle, App, AppContext, AsyncApp, Context, CursorStyle, DisplayId, FocusHandle,
    InteractiveElement, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    ParentElement, Pixels, Point, Render, Styled, Window,
};
use gpui_component::ActiveTheme;
use recorder::app::area_select::{self, bring_up_all, Done, Op, Picked, Purpose, Selection};
use recorder::capture::area::{Key, Monitor};
use recorder::i18n::tr;

use super::Call;
use crate::theme;

/// The open selector, shared by its windows.
pub struct Session {
    pub sel: Selection,
    done: Option<Done>,
    windows: Vec<(AnyWindowHandle, isize)>,
}

impl Session {
    pub fn new(monitors: Vec<Monitor>, done: Done) -> Rc<RefCell<Session>> {
        Rc::new(RefCell::new(Session { sel: Selection::new(monitors), done: Some(done), windows: Vec::new() }))
    }
}

thread_local! {
    static APP: RefCell<Option<AsyncApp>> = const { RefCell::new(None) };
    static BUSY: Cell<bool> = const { Cell::new(false) };
}

pub fn install(cx: &mut App) {
    APP.with(|a| *a.borrow_mut() = Some(cx.to_async()));
    BUSY.with(|b| b.set(false));
}

/// The `app::area_select` opener. Windows open asynchronously; `done` runs exactly once, later. A request while a
/// selector is open is answered "cancelled" at once.
pub fn open(_purpose: Purpose, done: Done) {
    let Some(cx) = APP.with(|a| a.borrow().clone()) else { return done(None) };
    if BUSY.with(|b| b.replace(true)) {
        return done(None);
    }
    cx.spawn(async move |cx| bring_up(done, cx).await).detach();
}

/// One hidden window per monitor, then all excluded from capture, then shown. Any failure cancels.
async fn bring_up(done: Done, cx: &mut AsyncApp) {
    let monitors = area_select::monitors();
    let session = Session::new(monitors.clone(), done);
    for (index, m) in monitors.iter().enumerate() {
        let shared = session.clone();
        let open = cx.update(|cx| {
            let display = DisplayId::new(m.handle);
            // changed on macOS only
            #[allow(unused_mut)]
            let mut options = super::options(Some(display));
            // no Win32 calls place and show the window there: gpui does both
            #[cfg(target_os = "macos")]
            if let Some(d) = cx.find_display(display) {
                options.window_bounds = Some(gpui::WindowBounds::Windowed(d.bounds()));
                options.show = true;
                options.focus = true;
            }
            cx.open_window(options, move |window, cx| {
                window.set_window_title(&tr("Select area"));
                let s = shared.clone();
                window.on_window_should_close(cx, move |_, cx| {
                    // once this close request has been answered: `finish` removes the window
                    let s = s.clone();
                    cx.spawn(async move |cx| cx.update(|cx| finish(&s, None, cx))).detach();
                    false
                });
                cx.new(|cx| SelectorView::new(shared, index, window, cx))
            })
        });
        let Ok(view) = open.await else { break };
        let hwnd = view.update(cx, |_, window, _| super::hwnd_of(window)).ok().flatten();
        let mut s = session.borrow_mut();
        // closed while the others were opening
        if s.done.is_none() {
            drop(s);
            let _ = view.update(cx, |_, window, _| window.remove_window());
            return;
        }
        // 0: no native window, so `bring_up_all` must not get that far
        s.windows.push((view.into(), hwnd.unwrap_or(0)));
    }
    let hwnds: Vec<isize> = session.borrow().windows.iter().map(|w| w.1).collect();
    // gpui's App is not borrowed here, so the messages these calls send can be handled
    let up = !monitors.is_empty()
        && hwnds.len() == monitors.len()
        && !hwnds.contains(&0)
        && bring_up_all(hwnds.len(), &mut |i, op| match op {
            Op::Create => {
                super::run(hwnds[i], Call::Frame);
                super::run(hwnds[i], Call::ExSelector);
                true
            }
            Op::Exclude => super::run(hwnds[i], Call::Exclude),
            Op::Show => {
                super::run(hwnds[i], Call::Place(monitors[i].rect));
                super::run(hwnds[i], Call::ShowNoActivate)
            }
        });
    if !up {
        cx.update(|cx| finish(&session, None, cx));
        return;
    }
    // the keyboard goes to the monitor under the mouse
    let under = super::cursor().and_then(|(x, y)| {
        monitors.iter().position(|m| (m.rect.x..m.rect.x + m.rect.w).contains(&x) && (m.rect.y..m.rect.y + m.rect.h).contains(&y))
    });
    super::run(hwnds[under.unwrap_or(0)], Call::ShowAndFocus);
}

/// Hides and closes every selector window and answers, once.
fn finish(session: &Rc<RefCell<Session>>, out: Picked, cx: &mut App) {
    let (done, windows) = {
        let mut s = session.borrow_mut();
        (s.done.take(), std::mem::take(&mut s.windows))
    };
    let Some(done) = done else { return };
    BUSY.with(|b| b.set(false));
    let exec = cx.foreground_executor().clone();
    for &(_, hwnd) in &windows {
        super::defer(&exec, move || {
            super::run(hwnd, Call::Hide);
        });
    }
    // later: the window this call comes from cannot be updated now
    cx.defer(move |cx| {
        for (w, _) in windows {
            let _ = w.update(cx, |_, window, _| window.remove_window());
        }
    });
    super::defer(&exec, move || done(out));
}

pub struct SelectorView {
    session: Rc<RefCell<Session>>,
    index: usize,
    focus: FocusHandle,
    /// Where the pressed drag began.
    start: Option<Point<Pixels>>,
}

impl SelectorView {
    pub fn new(session: Rc<RefCell<Session>>, index: usize, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        SelectorView { session, index, focus, start: None }
    }

    fn drag_to(&mut self, to: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(a) = self.start else { return };
        let xy = |p: Point<Pixels>| (f32::from(p.x), f32::from(p.y));
        let (dx, dy) = self.pushed(window);
        let on_screen = |(x, y): (f32, f32)| (x + dx, y + dy);
        self.session.borrow_mut().sel.drag(self.index, on_screen(xy(a)), on_screen(xy(to)), window.scale_factor());
        cx.refresh_windows(); // the other monitors are cleared
    }

    /// How far the window sits from its display's top left. macOS may keep a window under the menu bar; asked on the
    /// main display only, the one whose window origin gpui reports in the display's own coordinates.
    fn pushed(&self, _window: &Window) -> (f32, f32) {
        #[cfg(target_os = "macos")]
        if self.session.borrow().sel.handle(self.index) == Some(u64::from(recorder::platform::macos::display::main_id())) {
            let o = _window.bounds().origin;
            return (f32::from(o.x), f32::from(o.y));
        }
        (0., 0.)
    }

    fn key(&mut self, e: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let k = match e.keystroke.key.as_str() {
            "escape" => Key::Esc,
            "enter" => Key::Enter,
            "left" => Key::Left,
            "right" => Key::Right,
            "up" => Key::Up,
            "down" => Key::Down,
            _ => return,
        };
        let out = self.session.borrow_mut().sel.key(self.index, k, e.keystroke.modifiers.shift);
        cx.refresh_windows();
        if let Some(out) = out {
            finish(&self.session, out, cx);
        }
    }

    fn up(&mut self, e: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.drag_to(e.position, window, cx);
        self.start = None;
    }
}

impl Render for SelectorView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme::current(cx);
        let (dx, dy) = self.pushed(window);
        let (sel, label) = {
            let s = self.session.borrow();
            (s.sel.local(self.index, window.scale_factor()).map(|[x, y, w, h]| [x - dx, y - dy, w, h]), s.sel.label(self.index))
        };
        let dim = || div().absolute().bg(rgba(0x0000_0073));
        let root = div()
            .relative()
            .size_full()
            .font_family(cx.theme().font_family.clone())
            .text_color(t.foreground)
            .cursor(CursorStyle::Crosshair)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, window, cx| {
                    // Windows may not have given us the keyboard: one click does
                    window.focus(&this.focus, cx);
                    this.start = Some(e.position);
                }),
            )
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, window, cx| {
                if e.pressed_button == Some(MouseButton::Left) {
                    this.drag_to(e.position, window, cx);
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::up));
        let root = match sel {
            None => root.child(dim().size_full()),
            Some([x, y, w, h]) => root
                .child(dim().left_0().top_0().w_full().h(px(y)))
                .child(dim().left_0().top(px(y + h)).w_full().bottom_0())
                .child(dim().left_0().top(px(y)).w(px(x)).h(px(h)))
                .child(dim().left(px(x + w)).top(px(y)).right_0().h(px(h)))
                .child(
                    div()
                        .absolute()
                        .left(px(x - 2.))
                        .top(px(y - 2.))
                        .w(px(w + 4.))
                        .h(px(h + 4.))
                        .border_2()
                        .border_color(t.ring),
                )
                .child(
                    div()
                        .absolute()
                        .left(px(x))
                        .top(px((y - 28.).max(0.)))
                        .h(px(24.))
                        .px(px(6.))
                        .flex()
                        .items_center()
                        .rounded(px(4.))
                        .bg(t.card)
                        .text_size(px(12.))
                        .children(label),
                ),
        };
        root.child(
            div().absolute().left_0().top(px(24.)).w_full().flex().justify_center().child(
                div()
                    .h(px(32.))
                    .px(px(12.))
                    .flex()
                    .items_center()
                    .rounded(px(6.))
                    .bg(t.card)
                    .text_size(px(13.))
                    .child(tr("Drag to select · Enter to record · Esc to cancel")),
            ),
        )
    }
}
