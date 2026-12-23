//! The main window: title row, toolbar, status row, page column and page area (`ui/app.slint`).

use gpui::{
    div, px, size, App, AppContext, Context, Entity, FocusHandle, FontWeight, InteractiveElement, IntoElement, Modifiers, ParentElement,
    Render, Styled, Subscription, Task, Window, WindowBounds, WindowDecorations, WindowHandle, WindowOptions,
};
use gpui_component::{scroll::ScrollableElement, ActiveTheme, Root, TitleBar};

use crate::{
    editor::EditorPage,
    nav,
    devices::DeviceViews,
    finished::Fields,
    meetings::MeetingsPage,
    modal,
    workflow_edit::WorkflowViews,
    pages::{about::about, games::GamesPage, audio::AudioPage, general::GeneralPage, home::home, video::VideoPage},
    state::{AppState, Page},
    status, theme, toolbar,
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
    _visibility: Subscription,
    _tab: Subscription,
}

impl Shell {
    pub fn new(state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Shell {
        let general = cx.new(|cx| GeneralPage::new(state.clone(), window, cx));
        let video = cx.new(|cx| VideoPage::new(state.clone(), window, cx));
        let audio = cx.new(|cx| AudioPage::new(state.clone(), window, cx));
        let editor = cx.new(|cx| EditorPage::new(state.clone(), window, cx));
        let meetings = cx.new(|cx| MeetingsPage::new(state.clone(), window, cx));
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
            finished: Fields::new(window, cx),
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
            _visibility: visibility,
            _tab: tab,
        }
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme::current(cx);
        let family = cx.theme().font_family.clone();
        let s = self.state.read(cx);
        let (page, busy) = (s.page, s.busy);
        let name = match page {
            Page::Home => "page-home",
            Page::General => "page-general",
            Page::Video => "page-video",
            Page::Audio => "page-audio",
            Page::About => "page-about",
            _ => "page-empty",
        };
        let bar = toolbar::toolbar(&self.state, s, &t);
        let status = status::status_row(&self.state, s, &family, window, &t);
        let line = || div().w_full().h(px(1.)).flex_none().bg(t.border_hairline);
        let state = self.state.clone();
        let closing = self.state.clone();
        let videos = crate::videos::overlay(&state, window, cx, &t);
        let prompt = crate::meetings::prompt(&state, &self.prompt_not_now, &self.prompt_group, cx, &t);
        let notice = crate::meetings::notice(&state, &self.notice_ok, &self.notice_dialog, window, cx, &t);
        let banner = crate::meetings::banner(&state, cx, &t);
        let sync = crate::pages::games::overlay(&state, &self.sync_later, &self.sync_dialog, window, cx, &t);
        let consent = crate::consent::overlay(&state, &self.consent_deny, &self.consent_dialog, window, cx, &t);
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
                    .border_color(t.border_hairline)
                    .child(
                        div()
                            .flex()
                            .text_size(px(16.))
                            .font_weight(FontWeight::EXTRA_BOLD)
                            .child("RECORDER")
                            .child(div().text_color(t.rec).child("RS")),
                    ),
            )
            .child(bar)
            .child(status)
            .child(line())
            .children(banner)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .p(px(12.))
                    .gap(px(12.))
                    .child(
                        div().w(px(160.)).h_full().flex_none().child(
                            div().size_full().overflow_y_scrollbar().id("nav").child(nav::nav(
                                &self.state,
                                page,
                                busy,
                                &t,
                            )),
                        ),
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
                                    Page::Home => Some(home(&self.state, s, &self.home_focus, &t).into_any_element()),
                                    Page::General => Some(self.general.clone().into_any_element()),
                                    Page::Video => Some(self.video.clone().into_any_element()),
                                    Page::Audio => Some(self.audio.clone().into_any_element()),
                                    Page::About => Some(about(&self.state, s, &t).into_any_element()),
                                    Page::Agents => Some(crate::agents::page(&self.state, s, &t)),
                                    Page::Meetings => Some(self.meetings.clone().into_any_element()),
                                    Page::Games => Some(self.games.clone().into_any_element()),
                                    _ => None,
                                })
                            })),
                    ),
            )
            .children(crate::finished::waiting(&self.state, s, &t))
            .children(crate::finished::card(&self.state, s, &self.finished, &t))
            .children(prompt)
            .children(videos)
            .children(notice)
            .children(sync)
            .child(self.devices.clone())
            .child(self.workflows.clone())
            .children(consent)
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
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::centered(None, size(px(720.), px(520.)), cx)),
        window_min_size: Some(size(px(640.), px(480.))),
        titlebar: Some(TitleBar::title_bar_options()),
        window_decorations: Some(WindowDecorations::Client),
        app_owns_titlebar_drag: true,
        app_id: Some(recorder::platform::paths::app_name().into()),
        ..Default::default()
    };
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
