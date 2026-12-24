//! The main window: the title bar and overlays, around the Simple panel or the full layout (`ui/app.slint`).

use gpui::{
    div, px, size, AnyElement, App, AppContext, Context, Entity, FocusHandle, InteractiveElement, IntoElement, Modifiers, ParentElement,
    Pixels, Render, Size, Styled, Subscription, Task, Window, WindowBounds, WindowDecorations, WindowHandle, WindowOptions,
};
use gpui_component::{input::InputEvent, scroll::ScrollableElement, ActiveTheme, Root, TitleBar};

use crate::{
    editor::EditorPage,
    nav,
    devices::DeviceViews,
    finished::Fields,
    meetings::MeetingsPage,
    modal,
    simple,
    workflow_edit::WorkflowViews,
    pages::{about::about, games::GamesPage, audio::AudioPage, general::GeneralPage, home::home, video::VideoPage},
    state::{AppState, Page},
    status,
    theme::{self, Tokens},
    toolbar,
};

pub struct Shell {
    state: Entity<AppState>,
    /// Built once: a page keeps its scroll position and typed text while another one is shown.
    general: Entity<GeneralPage>,
    video: Entity<VideoPage>,
    audio: Entity<AudioPage>,
    editor: Entity<EditorPage>,
    home_focus: FocusHandle,
    games: Entity<GamesPage>,
    devices: Entity<DeviceViews>,
    meetings: Entity<MeetingsPage>,
    #[cfg(feature = "remote")]
    remote: Entity<crate::remote::RemoteView>,
    finished: Fields,
    workflows: Entity<WorkflowViews>,
    notice_ok: FocusHandle,
    notice_dialog: FocusHandle,
    prompt_not_now: FocusHandle,
    prompt_group: FocusHandle,
    sync_later: FocusHandle,
    sync_dialog: FocusHandle,
    consent_deny: FocusHandle,
    consent_dialog: FocusHandle,
    _observe: Subscription,
    _note: Subscription,
    _visibility: Subscription,
    _activation: Subscription,
    _tab: Subscription,
}

impl Shell {
    pub fn new(state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Shell {
        let general = cx.new(|cx| GeneralPage::new(state.clone(), window, cx));
        let video = cx.new(|cx| VideoPage::new(state.clone(), window, cx));
        let audio = cx.new(|cx| AudioPage::new(state.clone(), window, cx));
        let editor = cx.new(|cx| EditorPage::new(state.clone(), window, cx));
        let meetings = cx.new(|cx| MeetingsPage::new(state.clone(), window, cx));
        #[cfg(feature = "remote")]
        let remote = cx.new(|cx| crate::remote::RemoteView::new(state.clone(), window, cx));
        let (prompt_not_now, prompt_group) = (cx.focus_handle(), cx.focus_handle());
        // the prompt never takes the focus by itself; the first Tab lands on "Not now", then Tab cycles inside it
        let tab = {
            let (state, to, group) = (state.clone(), prompt_not_now.clone(), prompt_group.clone());
            cx.intercept_keystrokes(move |e, window, cx| {
                let k = &e.keystroke;
                let back = k.modifiers == Modifiers::shift();
                if k.key != "tab" || (k.modifiers.modified() && !back) {
                    return;
                }
                let s = state.read(cx);
                let blocked = s.meeting_notice_open
                    || s.agents.consent.core.borrow().is_open()
                    || s.devices.picker.model.open
                    || s.devices.windows.open
                    || s.videos.confirm.is_some()
                    || s.editing_workflows.is_some()
                    || s.gear_open
                    || s.games.core.as_ref().is_some_and(|g| g.sync_dialog.is_some());
                if s.meetings.prompt.is_none() || blocked {
                    return;
                }
                if group.contains_focused(window, cx) {
                    modal::step(&group, back, window, cx);
                } else if back {
                    return;
                } else {
                    window.focus(&to, cx);
                }
                cx.stop_propagation();
            })
        };
        let devices = cx.new(|cx| DeviceViews::new(state.clone(), window, cx));
        let games = cx.new(|cx| GamesPage::new(state.clone(), window, cx));
        let workflows = cx.new(|cx| WorkflowViews::new(state.clone(), window, cx));
        let observe = cx.observe(&state, |_, _, cx| cx.notify());
        let finished = Fields::new(window, cx);
        let note = cx.subscribe(finished.note(), |this: &mut Shell, note, e: &InputEvent, cx| {
            if matches!(e, InputEvent::Change) {
                let text = note.read(cx).value().to_string();
                this.state.update(cx, |s, _| s.card_note(text));
            }
        });
        // minimised, or otherwise not presented: the games page stops polling then
        let seen = |state: &Entity<AppState>, hidden: bool, cx: &mut App| {
            state.update(cx, |s, cx| {
                s.window_hidden = hidden;
                cx.notify();
            })
        };
        seen(&state, !window.is_visible(), cx);
        let visibility = {
            let state = state.clone();
            window.observe_window_visibility(move |v, _, cx| seen(&state, !v.is_visible(), cx))
        };
        // the resolution is changed somewhere else; coming back is when the old size would be read
        let activation = cx.observe_window_activation(window, |this: &mut Shell, window, cx| {
            if window.is_window_active() {
                this.state.update(cx, |s, cx| {
                    s.read_display();
                    cx.notify();
                });
            }
        });
        let closing = state.clone();
        window.on_window_should_close(cx, move |window, cx| crate::lifecycle::may_close(&closing, false, window, cx));
        Shell {
            state,
            general,
            video,
            audio,
            editor,
            home_focus: cx.focus_handle().tab_stop(true),
            games,
            devices,
            meetings,
            #[cfg(feature = "remote")]
            remote,
            finished,
            workflows,
            notice_ok: cx.focus_handle(),
            notice_dialog: cx.focus_handle(),
            prompt_not_now,
            prompt_group,
            sync_later: cx.focus_handle(),
            sync_dialog: cx.focus_handle(),
            consent_deny: cx.focus_handle(),
            consent_dialog: cx.focus_handle(),
            _observe: observe,
            _note: note,
            _visibility: visibility,
            _activation: activation,
            _tab: tab,
        }
    }
    /// The Agents page, with the Remote block under it in a build that has it.
    fn agents_page(&self, s: &AppState, t: &theme::Tokens) -> AnyElement {
        let page = crate::agents::page(&self.state, s, t);
        #[cfg(feature = "remote")]
        let page = div().flex().flex_col().gap(px(16.)).child(page).child(self.remote.clone()).into_any_element();
        page
    }

    /// Today's layout: toolbar, status row, page column and page area.
    fn advanced(&mut self, banner: Option<AnyElement>, window: &mut Window, cx: &mut Context<Self>, t: &Tokens) -> Vec<AnyElement> {
        let family = cx.theme().font_family.clone();
        let s = self.state.read(cx);
        let (page, busy, peek) = (s.page, s.busy, s.peek);
        let name = match page {
            Page::Home => "page-home",
            Page::General => "page-general",
            Page::Video => "page-video",
            Page::Audio => "page-audio",
            Page::About => "page-about",
            _ => "page-empty",
        };
        let bar = toolbar::toolbar(&self.state, s, t);
        let status = status::status_row(&self.state, s, &family, window, t);
        let line = div().w_full().h(px(1.)).flex_none().bg(t.border_hairline);
        let body = div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .p(px(12.))
                    .gap(px(12.))
                    .child(
                        div()
                            .w(px(160.))
                            .h_full()
                            .flex_none()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(div().flex_1().min_h_0().child(
                                div().size_full().overflow_y_scrollbar().id("nav").child(nav::nav(&self.state, page, busy, t)),
                            ))
                            .child(nav::mode_button(&self.state, peek, t)),
                    )
                    .child(div().w(px(1.)).h_full().flex_none().bg(t.border_hairline))
                    .child(
                        div()
                            .debug_selector(|| "page".into())
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            // the editor fills the page and scrolls only its side column
                            .children((page == Page::Editor).then(|| self.editor.clone()))
                            .children((page != Page::Editor).then(|| {
                                div().size_full().overflow_y_scrollbar().id(name).children(match page {
                                    Page::Home => Some(home(&self.state, s, &self.home_focus, t).into_any_element()),
                                    Page::General => Some(self.general.clone().into_any_element()),
                                    Page::Video => Some(self.video.clone().into_any_element()),
                                    Page::Audio => Some(self.audio.clone().into_any_element()),
                                    Page::About => Some(about(&self.state, s, t).into_any_element()),
                                    Page::Agents => Some(self.agents_page(s, t)),
                                    Page::Meetings => Some(self.meetings.clone().into_any_element()),
                                    Page::Games => Some(self.games.clone().into_any_element()),
                                    _ => None,
                                })
                            })),
                    );
        let mut rows = vec![bar.into_any_element(), status.into_any_element(), line.into_any_element()];
        rows.extend(banner);
        rows.push(body.into_any_element());
        rows
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme::current(cx);
        let state = self.state.clone();
        let closing = self.state.clone();
        let videos = crate::videos::overlay(&state, window, cx, &t);
        let prompt = crate::meetings::prompt(&state, &self.prompt_not_now, &self.prompt_group, window.viewport_size().width, cx, &t);
        let notice = crate::meetings::notice(&state, &self.notice_ok, &self.notice_dialog, window, cx, &t);
        let banner = crate::meetings::banner(&state, cx, &t);
        let sync = crate::pages::games::overlay(&state, &self.sync_later, &self.sync_dialog, window, cx, &t);
        let consent = crate::consent::overlay(&state, &self.consent_deny, &self.consent_dialog, window, cx, &t);
        let gear = simple::gear::overlay(&state, window, cx, &t);
        let setup = simple::setup::view(&state, window, cx, &t);
        self.finished.follow_language(window, cx);
        if let Some(note) = self.state.read(cx).finished.as_ref().map(|c| c.meta.note.clone()) {
            self.finished.show_note(&note, window, cx);
        }
        let simple = self.state.read(cx).simple_shown();
        // macOS: above whatever is shown, in both layouts
        let access = crate::access::strip(&self.state, self.state.read(cx), &t);
        // on for as long as the server listens, in both layouts
        #[cfg(feature = "remote")]
        let listening = crate::remote::indicator(self.state.read(cx), &t);
        #[cfg(not(feature = "remote"))]
        let listening: Option<AnyElement> = None;
        let body = if simple && self.state.read(cx).card_shown() {
            let s = self.state.read(cx);
            // the card has the window; "Done" brings the panel back
            let card = crate::finished::card(&self.state, s, &self.finished, &t);
            let scroll = div().size_full().overflow_y_scrollbar().id("finished-scroll").children(card);
            vec![
                div().w_full().flex_none().children(banner).into_any_element(),
                div().flex_1().min_h_0().child(scroll).into_any_element(),
            ]
        } else if simple {
            let panel = simple::panel::panel(&state, &t, window, cx);
            vec![
                div().w_full().flex_none().children(banner).into_any_element(),
                div().flex_1().min_h_0().child(panel).into_any_element(),
            ]
        } else {
            self.advanced(banner, window, cx, &t)
        };
        let s = self.state.read(cx);
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(t.background)
            .text_color(t.foreground)
            // the title row is the title bar: GNOME Wayland draws none, so it also moves and closes the window
            .child(
                TitleBar::new()
                    .h(px(40.))
                    // 80 clears the window buttons macOS draws over the bar
                    .pl(px(if cfg!(target_os = "macos") { 80. } else { 20. }))
                    // Linux draws its own close button, which skips `on_window_should_close`
                    .on_close_window(move |_, window, cx| {
                        if crate::lifecycle::may_close(&closing, false, window, cx) {
                            window.remove_window();
                        }
                    })
                    .bg(t.background)
                    .border_color(t.border_hairline),
            )
            .children(access)
            .children(listening)
            .children(body)
            .children(crate::finished::waiting(&self.state, s, &t))
            .children((!simple).then(|| crate::finished::card(&self.state, s, &self.finished, &t)).flatten())
            .children(prompt)
            .children(videos)
            .children(notice)
            .children(sync)
            .children(gear)
            .children(setup)
            .child(self.devices.clone())
            .child(self.workflows.clone())
            .children(consent)
    }
}

/// The size the window has in each layout.
pub fn window_size(simple: bool) -> Size<Pixels> {
    if simple {
        size(px(360.), px(440.))
    } else {
        size(px(720.), px(520.))
    }
}

/// What `open` asks the platform for.
pub fn options(simple: bool, cx: &mut App) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::centered(None, window_size(simple), cx)),
        window_min_size: Some(size(px(320.), px(400.))),
        titlebar: Some(TitleBar::title_bar_options()),
        window_decorations: Some(WindowDecorations::Client),
        app_owns_titlebar_drag: true,
        app_id: Some(recorder::platform::notify::APP_ID.into()),
        ..Default::default()
    }
}

/// Opens the main window; `main` decides whether closing it quits. A task because gpui opens windows
/// asynchronously: await it to learn whether the window could be created.
pub fn open(state: Entity<AppState>, cx: &mut App) -> Task<gpui::Result<WindowHandle<Root>>> {
    // With no display server gpui falls back to a headless platform that opens invisible windows, which
    // would leave the app running with nothing to close.
    if cx.compositor_name() == "headless" {
        return Task::ready(Err(gpui::private::anyhow::anyhow!("no Wayland or X11 display")));
    }
    let simple = state.read(cx).simple_shown();
    let options = options(simple, cx);
    cx.open_window(options, |window, cx| {
        window.set_window_title("recorder-rs");
        #[cfg(windows)]
        {
            let app = state.clone();
            crate::win::quit_with_main_window(window.window_handle().window_id(), move |cx| app.read(cx).tray, |cx| cx.quit(), cx);
        }
        theme::follow(window, cx);
        let view = cx.new(|cx| Shell::new(state, window, cx));
        cx.new(|cx| Root::new(view, window, cx))
    })
}
