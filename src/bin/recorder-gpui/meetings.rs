//! Meeting detection for this front end (`recorder::app::meeting`): the host, the 2 s poll, the Meetings page, the
//! first-time notice, the non-modal prompt and the capture banner.

use std::{sync::Arc, time::Duration};

use gpui::{
    div, prelude::FluentBuilder as _, px, AnyElement, App, ClickEvent, Context, Entity, FocusHandle,
    FontWeight, InteractiveElement, IntoElement, KeyDownEvent, ParentElement, Pixels, Render, StatefulInteractiveElement,
    Styled, Subscription, Window,
};
use gpui_component::{searchable_list::SearchableVec, select::SelectEvent};
use recorder::app::{
    indicator::{self, StripFor},
    meeting::{self as core, MeetingHost, MeetingPost, Shared},
    record::{stop_when_ready, Ctx},
    settings::Controls,
};
use recorder::i18n::tr;
use recorder::meeting::{
    system_sources,
    win::Rect,
    MeetingApp, Sources,
};
use recorder::platform::caps::Capability;

use crate::{
    host::{self, Msg, UiHost},
    modal::{self, act, button, face, Look},
    state::AppState,
    theme::{self, Tokens},
    widgets::{hinted, page_title, setting_row, toggle, Choice, Opt},
};

/// Enter and Space do nothing on the prompt for this long after it appears.
pub const PROMPT_ARM: Duration = Duration::from_millis(500);

pub struct Meetings {
    pub shared: Shared,
    /// Tests put a fake here before `start`.
    pub src: Arc<dyn Sources + Send + Sync>,
    pub prompt: Option<MeetingApp>,
    pub armed: bool,
    /// The advisory "may be blocking screen capture" line.
    pub warning: Option<String>,
}

impl Default for Meetings {
    fn default() -> Self {
        Meetings { shared: Default::default(), src: system_sources(), prompt: None, armed: false, warning: None }
    }
}

/// The Stop button of every strip: the same stop as REC, kept until a start in flight has landed.
pub(crate) fn strip_stop(jobs: std::sync::mpsc::Sender<Msg>, ctx: &Ctx) -> indicator::Stop {
    let ctx = ctx.clone();
    Box::new(move || {
        let ctx = ctx.clone();
        let _ = jobs.send(Msg::Meeting(Box::new(move |h| stop_when_ready(h, &ctx))));
    })
}

impl MeetingHost for UiHost<'_> {
    fn exporting(&self) -> bool {
        self.0.borrow().ed.export.view.exporting
    }
    fn agent_job(&self) -> bool {
        self.0.borrow().agent_job_running()
    }
    fn meeting_post(&self) -> MeetingPost {
        let jobs = std::sync::Mutex::new(self.0.borrow().jobs.clone());
        Arc::new(move |job| jobs.lock().unwrap_or_else(|e| e.into_inner()).send(Msg::Meeting(job)).is_ok())
    }
    fn status(&self) -> String {
        self.0.borrow().status.to_string()
    }
    fn set_prompt(&self, app: Option<MeetingApp>) {
        let mut s = self.0.borrow_mut();
        if s.meetings.prompt != app {
            s.meetings.prompt = app;
            s.meetings.armed = false;
            // not to be missed while minimised
            if let Some(app) = app {
                (s.sys.notify)(&core::prompt_text(app), "");
                s.devices.activate = true;
            }
        }
    }
    /// The strip's Stop button is the same stop as REC. Without a strip the reason is reported and nothing starts.
    fn show_indicator(&self, app: MeetingApp, ctx: &Ctx) -> Result<(), String> {
        let stop = strip_stop(self.0.borrow().jobs.clone(), ctx);
        indicator::show(StripFor::Meeting(app), stop).map(drop).map_err(|e| {
            let why = self.0.borrow().reasons.get(Capability::RecIndicator).to_owned();
            if why.is_empty() {
                e
            } else {
                why
            }
        })
    }
    fn indicator_rect(&self) -> Option<Rect> {
        indicator::rect()
    }
    fn set_capture_warning(&self, text: Option<String>) {
        self.0.borrow_mut().meetings.warning = text;
    }
    fn set_never(&self, app: MeetingApp) {
        let mut s = self.0.borrow_mut();
        *match app {
            MeetingApp::Teams => &mut s.controls.meeting_teams_index,
            MeetingApp::Zoom => &mut s.controls.meeting_zoom_index,
            MeetingApp::Meet => &mut s.controls.meeting_meet_index,
        } = 2;
    }
}

/// Runs a prompt button through the shared rules.
fn answer(state: &Entity<AppState>, cx: &mut App, f: fn(&UiHost, &Ctx, &mut core::State)) {
    host::with_host(state, cx, |h, ctx| {
        let shared = h.0.borrow().meetings.shared.clone();
        let mut st = core::lock(&shared);
        f(h, ctx, &mut st);
    });
}

fn record(h: &UiHost, ctx: &Ctx, st: &mut core::State) {
    core::record(h, ctx, st);
}

fn not_now(h: &UiHost, _: &Ctx, st: &mut core::State) {
    core::not_now(h, st);
}

fn never(h: &UiHost, ctx: &Ctx, st: &mut core::State) {
    core::never(h, ctx, st);
}

/// The 2 s poll, and the arming of a new prompt.
pub fn start(state: &Entity<AppState>, cx: &mut App) {
    let weak = state.downgrade();
    cx.spawn(async move |cx| loop {
        cx.background_executor().timer(core::POLL).await;
        let Some(state) = weak.upgrade() else { break };
        cx.update(|cx| {
            host::with_host(&state, cx, |h, ctx| {
                let (shared, src) = {
                    let s = h.0.borrow();
                    (s.meetings.shared.clone(), s.meetings.src.clone())
                };
                core::tick(h, ctx, &shared, &src);
            })
        });
    })
    .detach();
    let mut seen = None;
    cx.observe(state, move |state, cx| {
        let prompt = state.read(cx).meetings.prompt;
        if prompt == seen {
            return;
        }
        seen = prompt;
        let window = state.read(cx).window;
        flash(window, prompt.is_some(), cx);
        if prompt.is_none() {
            return;
        }
        let weak = state.downgrade();
        cx.spawn(async move |cx| {
            cx.background_executor().timer(PROMPT_ARM).await;
            let _ = weak.update(cx, |s, cx| {
                s.meetings.armed = s.meetings.prompt == prompt;
                cx.notify();
            });
        })
        .detach();
    })
    .detach();
}

/// Taskbar flash until the window is in front, for when the system refuses to bring it forward.
#[cfg(windows)]
fn flash(window: Option<gpui::WindowHandle<gpui_component::Root>>, on: bool, cx: &mut App) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        FlashWindowEx, FLASHWINFO, FLASHW_STOP, FLASHW_TIMERNOFG, FLASHW_TRAY,
    };
    let Some(window) = window else { return };
    cx.defer(move |cx| {
        let hwnd = window.update(cx, |_, window, _| match HasWindowHandle::window_handle(window).map(|h| h.as_raw()) {
            Ok(RawWindowHandle::Win32(w)) => Some(w.hwnd.get()),
            _ => None,
        });
        let Ok(Some(hwnd)) = hwnd else { return };
        let info = FLASHWINFO {
            cbSize: std::mem::size_of::<FLASHWINFO>() as u32,
            hwnd: HWND(hwnd as _),
            dwFlags: if on { FLASHW_TRAY | FLASHW_TIMERNOFG } else { FLASHW_STOP },
            uCount: 0,
            dwTimeout: 0,
        };
        unsafe {
            let _ = FlashWindowEx(&info);
        }
    });
}

#[cfg(not(windows))]
fn flash(_: Option<gpui::WindowHandle<gpui_component::Root>>, _on: bool, _: &mut App) {}

pub struct MeetingsPage {
    state: Entity<AppState>,
    choices: [Choice; 3],
    _subscriptions: Vec<Subscription>,
}

fn choice_labels() -> Vec<gpui::SharedString> {
    ["Ask me", "Start automatically", "Never"].map(|s| tr(s).into_owned().into()).to_vec() // tr
}

fn indexes(s: &AppState) -> [i32; 3] {
    [s.controls.meeting_teams_index, s.controls.meeting_zoom_index, s.controls.meeting_meet_index]
}

impl MeetingsPage {
    pub fn new(state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let at = indexes(state.read(cx));
        let choices = at.map(|i| Choice::new(choice_labels(), i, window, cx));
        let mut subscriptions = vec![cx.observe(&state, |_, _, cx| cx.notify())];
        for (app, choice) in choices.iter().enumerate() {
            subscriptions.push(cx.subscribe_in(&choice.state, window, move |this: &mut Self, _, event, _, cx| {
                if let SelectEvent::<SearchableVec<Opt>>::Confirm(Some(index)) = event {
                    let index = *index as i32;
                    this.state.update(cx, |s, cx| {
                        s.edit(cx, |c| {
                            *[&mut c.meeting_teams_index, &mut c.meeting_zoom_index, &mut c.meeting_meet_index][app] =
                                index;
                        })
                    });
                }
            }));
        }
        MeetingsPage { state, choices, _subscriptions: subscriptions }
    }
}

/// The page note and the first-time notice: what detection reads differs by system.
fn privacy_texts(windows: bool) -> [&'static str; 2] {
    if windows {
        [
            "Privacy: everything stays on this computer. Detection reads whether the microphone is in use, the names of running programs and window titles (never stored).", // tr
            "Detection only asks you before anything is recorded. It reads whether the microphone is in use and the names of running programs and open window titles; titles are never stored. Nothing is recorded without your click unless you set an app to Start automatically.\n\nYou are responsible for telling the other participants that you are recording.", // tr
        ]
    } else {
        [
            "Privacy: everything stays on this computer. Detection reads which programs are using the microphone (never stored).", // tr
            "Detection only asks you before anything is recorded. It reads which programs are using the microphone. Nothing is recorded without your click unless you set an app to Start automatically.\n\nYou are responsible for telling the other participants that you are recording.", // tr
        ]
    }
}

fn translated(s: &'static str) -> gpui::SharedString {
    tr(s).into_owned().into()
}

impl Render for MeetingsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme::current(cx);
        let s = self.state.read(cx);
        let at = indexes(s);
        for (choice, i) in self.choices.iter_mut().zip(at) {
            choice.sync(choice_labels(), i, window, cx);
        }
        let s = self.state.read(cx);
        let why = s.reasons.get(Capability::MeetingCapture).to_owned();
        let strip = s.reasons.get(Capability::RecIndicator).to_owned();
        let per_app = s.reasons.get(Capability::PerAppAudio).to_owned();
        let (detect, only) = (s.controls.meeting_detect, s.controls.meeting_audio_only);
        let note = |text: gpui::SharedString| div().text_size(px(13.)).text_color(t.muted_foreground).child(text);
        let section = |text: &'static str| div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).child(translated(text));
        let switch = |id: &'static str, on: bool, label: &'static str, reason: &str, disabled: bool, set: fn(&mut Controls, bool)| {
            let state = self.state.clone();
            let toggle = toggle(id, on, disabled, move |on, _, cx| {
                let on = *on;
                state.update(cx, |s, cx| s.edit(cx, |c| set(c, on)));
            })
            .label(translated(label));
            hinted(id, (!reason.is_empty()).then(|| reason.to_owned().into()), toggle)
        };
        let row = |label: &'static str, id: &'static str, choice: &Choice| {
            setting_row(label, hinted(id, None, choice.render(!detect)))
        };
        div()
            .flex()
            .flex_col()
            .gap(px(16.))
            .pr(px(12.))
            .child(page_title(tr("Meetings").into_owned()))
            .child(section("Detection")) // tr
            .child(switch("meeting-detect", detect, "Detect meetings", &why, !why.is_empty(), |c, on| c.meeting_detect = on)) // tr
            .when(!why.is_empty(), |d| d.child(note(why.clone().into())))
            .when(why.is_empty() && !strip.is_empty(), |d| d.child(note(strip.clone().into())))
            .child(note(translated("Off by default. When on, the app only asks you; it never records on its own unless you choose Start automatically for an app below."))) // tr
            .child(note(translated(privacy_texts(cfg!(windows))[0])))
            .child(row("Teams", "meeting-teams", &self.choices[0]))
            .child(row("Zoom", "meeting-zoom", &self.choices[1]))
            .child(row("Google Meet", "meeting-meet", &self.choices[2]))
            .child(section("Audio")) // tr
            .child(switch("meeting-audio", only, "Record only the meeting app's audio", &per_app, !detect || !per_app.is_empty(), |c, on| c.meeting_audio_only = on)) // tr
            .child(note(translated("If the app's own audio cannot be captured, all system sound is recorded instead and the recording says so."))) // tr
    }
}

/// The first-time notice.
pub fn notice(state: &Entity<AppState>, ok: &FocusHandle, dialog: &FocusHandle, window: &mut Window, cx: &mut App, t: &Tokens) -> Option<AnyElement> {
    if !state.read(cx).meeting_notice_open {
        return None;
    }
    modal::keep_focus(dialog, ok, window, cx);
    let done = {
        let state = state.clone();
        act(move |_, cx| state.update(cx, |s, cx| s.notice_ok(cx)))
    };
    let card = div()
        .flex()
        .flex_col()
        .gap(px(12.))
        .child(modal::title(tr("Meeting detection is on").into_owned()))
        .child(modal::text(tr(privacy_texts(cfg!(windows))[1]).into_owned(), t))
        .child(modal::buttons().child(button("notice-ok", "OK", Look::Primary, true, Some(ok), t, done.clone())));
    Some(modal::modal("meeting-notice", dialog, card, done, t))
}

/// "Meeting detected — Record?": never takes the focus by itself.
pub fn prompt(state: &Entity<AppState>, not_now_focus: &FocusHandle, group: &FocusHandle, width: Pixels, cx: &App, t: &Tokens) -> Option<AnyElement> {
    let s = state.read(cx);
    let app = s.meetings.prompt?;
    let armed = s.meetings.armed;
    let choice = |id: &'static str, label: gpui::SharedString, look: Look, f: fn(&UiHost, &Ctx, &mut core::State)| {
        let state = state.clone();
        face(id, label, look, true, t).on_click(move |e: &ClickEvent, _, cx| {
            if armed || !matches!(e, ClickEvent::Keyboard(_)) {
                answer(&state, cx, f);
            }
        })
    };
    let escape = state.clone();
    let inside = group.clone();
    let ring = t.ring;
    Some(
        div()
            .id("meeting-prompt")
            .debug_selector(|| "meeting-prompt".into())
            .track_focus(group)
            .on_key_down(move |e: &KeyDownEvent, window, cx| {
                match e.keystroke.key.as_str() {
                    "escape" => answer(&escape, cx, not_now),
                    "right" => modal::step(&inside, false, window, cx),
                    "left" => modal::step(&inside, true, window, cx),
                    _ => return,
                }
                cx.stop_propagation();
            })
            .absolute()
            .right(px(16.))
            .bottom(px(16.))
            .w(px(380.).min(width - px(32.)))
            .flex()
            .flex_col()
            .gap(px(12.))
            .p(px(16.))
            .bg(t.card)
            .text_color(t.foreground)
            .border_1()
            .border_color(t.border_hairline_strong)
            .rounded(theme::RADIUS_LG)
            .shadow_lg()
            .occlude()
            .child(div().text_size(px(14.)).child(core::prompt_text(app)))
            .child(
                modal::buttons()
                    .flex_wrap()
                    .child(choice("meeting-never", core::never_text(app).into(), Look::Outline, never).tab_index(0).focus_visible(move |d| d.border_color(ring)))
                    .child(choice("meeting-not-now", translated("Not now"), Look::Outline, not_now).track_focus(&not_now_focus.clone().tab_stop(true)).focus_visible(move |d| d.border_color(ring))) // tr
                    .child(choice("meeting-record", translated("Record"), Look::Primary, record).tab_index(0).focus_visible(move |d| d.border_color(ring))), // tr
            )
            .into_any_element(),
    )
}

/// The advisory line above the page.
pub fn banner(state: &Entity<AppState>, cx: &App, t: &Tokens) -> Option<AnyElement> {
    let text = state.read(cx).meetings.warning.clone()?;
    let state = state.clone();
    let dismiss = act(move |_, cx| {
        state.update(cx, |s, cx| {
            s.meetings.warning = None;
            cx.notify();
        })
    });
    Some(
        div()
            .debug_selector(|| "capture-banner".into())
            .flex()
            .flex_none()
            .items_center()
            .gap(px(12.))
            .px(px(12.))
            .py(px(8.))
            .border_l_4()
            .border_color(t.destructive)
            .bg(t.card)
            .child(div().flex_1().min_w_0().text_size(px(13.)).child(text))
            .child(button("capture-dismiss", tr("Dismiss").into_owned(), Look::Outline, true, None, t, dismiss))
            .into_any_element(),
    )
}

#[cfg(test)]
mod privacy_tests {
    /// Only Windows detection reads window titles; the sound server says who records elsewhere.
    #[test]
    fn privacy_text_mentions_window_titles_on_windows_only() {
        for (windows, texts) in [(true, super::privacy_texts(true)), (false, super::privacy_texts(false))] {
            for t in texts {
                assert_eq!(t.contains("window titles"), windows, "{t}");
            }
        }
    }
}
