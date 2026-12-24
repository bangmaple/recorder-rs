//! Agent access: `UiHost` as the shared `AgentHost`, the server's start and stop, and the Agents page
//! (`ui/pages/agents.slint`).

use recorder::i18n::{tr, trf};
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Mutex},
};

use gpui::{div, px, AnyElement, App, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement, Styled};
use recorder::app::{
    agent::{show_if_current, AgentHost, AgentPost, Dispatcher, EditorState, Mcp, RETRY_STEP},
    record::{Ctx, Host},
    settings::{apply_patch, Controls},
};
use recorder::audio::devices::InputDevice;
use recorder::control::{activity::ActivityLog, names, pipe, settings_patch::SettingsPatch, wire};

use crate::{
    consent::{self, Asker, ConsentUi},
    host::{self, Msg, UiHost},
    modal::{act, button, Look},
    state::AppState,
    theme::{self, Tokens},
    videos::{Done, Trash},
    widgets::toggle,
};

const LOG_LINES: usize = 500;

/// Name, file, the mover and what hears the result.
type Move = (String, PathBuf, Trash, Done);

#[derive(Default)]
pub struct Agents {
    pub dispatcher: Option<Rc<Dispatcher>>,
    pub mcp: Option<Rc<RefCell<Mcp>>>,
    pub consent: Rc<ConsentUi>,
    /// Why access does not work; empty when fine.
    pub state_line: String,
    /// Newest first.
    pub activity: Vec<String>,
    /// The inline "are you sure" under Regenerate token.
    pub confirming: bool,
    /// Files an agent's delete wants moved: the move needs the context, `with_host` does it.
    pub trash: Vec<Move>,
#[allow(clippy::type_complexity)]
    pub copy: Option<fn(&str) -> Result<(), String>>,
}

impl AppState {
    pub fn agent_job_running(&self) -> bool {
        self.agents.dispatcher.as_ref().is_some_and(|d| d.agent_job.load(std::sync::atomic::Ordering::SeqCst))
    }
}

impl AgentHost for UiHost<'_> {
    fn dispatcher(&self) -> Option<Rc<Dispatcher>> {
        self.read(|s| s.agents.dispatcher.clone())
    }
    fn agent_post(&self) -> AgentPost {
        let jobs = Mutex::new(self.read(|s| s.jobs.clone()));
        Arc::new(move |job| jobs.lock().unwrap_or_else(|e| e.into_inner()).send(Msg::Agent(job)).is_ok())
    }
    fn exporting(&self) -> bool {
        self.read(|s| s.ed.export.view.exporting)
    }
    fn mcp_enabled(&self) -> bool {
        Host::settings(self).mcp_enabled
    }
    fn editor(&self) -> EditorState {
        self.read(|s| {
            s.ed.editor.session.as_ref().map_or_else(Default::default, |e| EditorState {
                dirty: e.is_dirty(),
                name: e.selected_path().file_name().map(|n| n.to_string_lossy().into_owned()),
                clips: e.clip_list().into_iter().map(|(n, _)| n).collect(),
            })
        })
    }
    fn open_editor(&self, paths: Vec<PathBuf>) -> Result<(), String> {
        self.0.borrow_mut().agent_open = Some(paths);
        Ok(())
    }
    fn status_game(&self, ctx: &Ctx) -> Option<String> {
        recorder::app::games::status_game(ctx)
    }
    fn trash(
        &self,
        name: String,
        path: PathBuf,
        trash: Box<dyn FnOnce(&Path) -> Result<(), String> + Send>,
        done: Box<dyn FnOnce(Result<(), String>) + Send>,
    ) {
        self.0.borrow_mut().agents.trash.push((name, path, trash, done));
    }
    fn apply_patch(&self, p: &SettingsPatch, mics: &[InputDevice]) -> Result<(), String> {
        let mut state = self.0.borrow_mut();
        let state = &mut **state;
        apply_patch(p, &mut state.controls, &mut state.store.stash, mics)?;
        // `with_host` saves it and brings the page up to date, as after the user's own change
        state.patched = true;
        Ok(())
    }
    fn set_agent_state(&self, line: &str) {
        self.0.borrow_mut().agents.state_line = line.into();
    }
    fn set_agent_activity(&self, lines: Vec<String>) {
        self.0.borrow_mut().agents.activity = lines;
    }
    fn copy_text(&self, text: &str) -> Result<(), String> {
        match self.read(|s| s.agents.copy) {
            Some(copy) => copy(text),
            None => recorder::platform::clipboard::set_text(None, text),
        }
    }
}

/// Where access lives and what it runs on; tests replace all of it.
pub struct Setup {
    pub pipe: Result<String, String>,
    pub token: Result<PathBuf, String>,
    pub log: ActivityLog,
    pub new_token: fn() -> Result<String, String>,
    pub tune: fn(&mut Dispatcher),
}

impl Setup {
    pub fn real() -> Setup {
        Setup {
            pipe: pipe::pipe_name(),
            token: wire::token_path(),
            log: ActivityLog::new(ActivityLog::default_path(), LOG_LINES),
            new_token: wire::new_token,
            tune: |_| {},
        }
    }
}

/// Wires agent access; the server runs only when the saved switch is on.
pub fn start(state: &Entity<AppState>, setup: Setup, cx: &mut App) {
    let Setup { pipe, token, log, new_token, tune } = setup;
    let clock = cx.background_executor().clone();
    let read = host::with_host(state, cx, |h, ctx| {
        let consent = h.read(|s| s.agents.consent.clone());
        *consent.now.borrow_mut() = Box::new(move || clock.now());
        let mut d = Dispatcher::new(ctx.clone(), Box::new(Asker(consent)), names::list, names::info);
        tune(&mut d);
        h.0.borrow_mut().agents.dispatcher = Some(Rc::new(d));
        let (token_file, token_error) = match token {
            Ok(p) => (p, None),
            Err(e) => (PathBuf::new(), Some(e)),
        };
        let mut m = Mcp::new(h, pipe, token_file, log, new_token);
        m.token_error = token_error;
        m.retry_from = Some(std::time::Instant::now());
        m.set_enabled(h, h.mcp_enabled());
        let read = (m.log.clone(), m.gen.clone());
        h.0.borrow_mut().agents.mcp = Some(Rc::new(RefCell::new(m)));
        read
    });
    let (log, gen) = read;
    let from = gen.load(std::sync::atomic::Ordering::SeqCst);
    let lines = cx.background_executor().spawn(async move { log.lines() });
    let weak = state.downgrade();
    cx.spawn(async move |cx| {
        let lines = lines.await;
        if let Some(state) = weak.upgrade() {
            cx.update(|cx| host::with_host(&state, cx, |h, _| show_if_current(h, &gen, from, lines)));
        }
    })
    .detach();
    // the consent countdown and the retry of a startup "already served"
    let weak = state.downgrade();
    cx.spawn(async move |cx| loop {
        cx.background_executor().timer(RETRY_STEP).await;
        let Some(state) = weak.upgrade() else { break };
        cx.update(|cx| {
            consent::tick(&state, cx);
            let Some(mcp) = state.read(cx).agents.mcp.clone() else { return };
            if mcp.borrow().retry_from.is_some() {
                host::with_host(&state, cx, |h, _| mcp.borrow_mut().retry_tick(h, std::time::Instant::now()));
            }
        });
    })
    .detach();
}

/// The access switch: saved, then the server follows.
pub fn set_access(state: &Entity<AppState>, on: bool, cx: &mut App) {
    state.update(cx, |s, cx| {
        s.agents.confirming = false;
        s.edit(cx, |c| c.mcp_enabled = on);
    });
    let Some(mcp) = state.read(cx).agents.mcp.clone() else { return };
    let failed = host::with_host(state, cx, |h, _| {
        mcp.borrow_mut().set_enabled(h, on);
        on && h.0.borrow().agents.state_line.starts_with(&trf("Agent access is off: {0}", &[&""]))
    });
    // the reason stays on the page; only the switch and the saved setting go back
    if failed {
        state.update(cx, |s, cx| s.edit(cx, |c| c.mcp_enabled = false));
    }
}

fn regenerate(state: &Entity<AppState>, cx: &mut App) {
    let Some(mcp) = state.read(cx).agents.mcp.clone() else { return };
    host::with_host(state, cx, |h, _| {
        h.0.borrow_mut().agents.confirming = false;
        let m = mcp.borrow();
        match m.regenerate_token() {
            Ok(()) => Host::set_status(h, tr("Agent access token regenerated").into_owned()),
            Err(e) => m.set_state(h, &trf("Could not regenerate the token: {0}", &[&e])),
        }
    });
}

fn clear(state: &Entity<AppState>, cx: &mut App) {
    let Some(mcp) = state.read(cx).agents.mcp.clone() else { return };
    let m = mcp.borrow();
    // before the file is emptied: a read made earlier is now stale
    m.gen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let cleared = m.log.clear();
    state.update(cx, |s, cx| match cleared {
        Ok(()) => {
            s.agents.activity.clear();
            cx.notify();
        }
        Err(e) => s.set_status(trf("Could not clear the agent activity: {0}", &[&e]), cx),
    });
}

fn copy(state: &Entity<AppState>, cx: &mut App) {
    host::with_host(state, cx, |h, _| {
        let done = recorder::app::agent::copy_command_for_this_exe().and_then(|t| h.copy_text(&t));
        Host::set_status(h, done.map_or_else(|e| e, |()| tr("Setup command copied").into_owned()));
    });
}

pub(crate) fn heading(text: String) -> gpui::Div {
    div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).child(text)
}

pub(crate) fn note(text: impl Into<gpui::SharedString>, t: &Tokens) -> gpui::Div {
    div().text_size(px(13.)).text_color(t.muted_foreground).child(text.into())
}

pub(crate) fn block() -> gpui::Div {
    div().flex().flex_col().flex_none().gap(px(6.))
}

pub(crate) fn switch_row(
    id: &'static str,
    label: String,
    on: bool,
    state: &Entity<AppState>,
    change: impl Fn(&Entity<AppState>, bool, &mut App) + 'static,
) -> gpui::Div {
    let state = state.clone();
    div()
        .flex()
        .items_center()
        .gap(px(10.))
        .child(
            div()
                .debug_selector(move || id.into())
                .child(toggle(id, on, false, move |on, _, cx| change(&state, *on, cx))),
        )
        .child(div().text_size(px(14.)).child(label))
}

pub fn page(state: &Entity<AppState>, s: &AppState, t: &Tokens) -> AnyElement {
    let c: &Controls = &s.controls;
    let a = &s.agents;
    let token = a.mcp.as_ref().map(|m| m.borrow().token_file.display().to_string()).unwrap_or_default();
    let on = |f: fn(&Entity<AppState>, &mut App)| {
        let state = state.clone();
        act(move |_, cx| f(&state, cx))
    };
    let confirming = |to: bool| {
        let state = state.clone();
        act(move |_, cx| {
            state.update(cx, |s, cx| {
                s.agents.confirming = to;
                cx.notify();
            })
        })
    };
    let after = [tr("Do nothing").into_owned(), tr("Open in editor").into_owned(), tr("Play in default player").into_owned()];
    let picked = c.after_record_agent_index;
    div()
        .flex()
        .flex_col()
        .gap(px(16.))
        .pr(px(16.))
        .child(div().text_size(px(20.)).font_weight(FontWeight::SEMIBOLD).child(tr("Agents").into_owned()))
        .child(note(tr("AI agents such as Claude Code can see your recordings and their details, and ask to start or stop a recording, export, transcribe, open in the editor or delete files. Starting a recording and deleting a file always need your click on a confirmation here. Everything agents ask for is listed below.").into_owned(), t))
        .child(
            block()
                .child(switch_row("agents-access", tr("Allow AI agents to control the recorder").into_owned(), c.mcp_enabled, state, set_access))
                .children((!a.state_line.is_empty()).then(|| div().debug_selector(|| "agents-state".into()).text_size(px(13.)).child(a.state_line.clone()))),
        )
        .child(
            block()
                .child(switch_row("agents-stop", tr("Agents may stop my recordings").into_owned(), c.mcp_can_stop_user, state, |state, on, cx| {
                    state.update(cx, |s, cx| s.edit(cx, |c| c.mcp_can_stop_user = on))
                }))
                .child(note(tr("When off, an agent can only stop a recording it started itself, never one you started with REC or F12.").into_owned(), t)),
        )
        .child(block().child(heading(tr("After an agent's recording").into_owned())).child(div().flex().gap(px(8.)).children(after.iter().enumerate().map(|(i, label)| {
            let state = state.clone();
            let id = ["after-agent-nothing", "after-agent-editor", "after-agent-play"][i];
            let look = if picked == i as i32 { Look::Primary } else { Look::Outline };
            button(id, label.clone(), look, true, None, t, act(move |_, cx| state.update(cx, |s, cx| s.edit(cx, |c| c.after_record_agent_index = i as i32))))
        }))))
        .child(
            block()
                .child(heading(tr("Connect an agent").into_owned()))
                .child(note(tr("Copies the Claude Code command that registers recorder-mcp; it contains no secret.").into_owned(), t))
                .child(div().flex().child(button("agents-copy", tr("Copy setup command").into_owned(), Look::Outline, true, None, t, on(copy)))),
        )
        .child(
            block()
                .child(heading(tr("Access token").into_owned()))
                .child(note(tr("A new token is made each time access is switched on and kept in {token}. Only your account can read it.").replace("{token}", &token.to_string()), t))
                .child(div().flex().child(button("agents-regenerate", tr("Regenerate token").into_owned(), Look::Outline, c.mcp_enabled, None, t, confirming(true))))
                .children((a.confirming && c.mcp_enabled).then(|| {
                    block()
                        .child(div().text_size(px(13.)).child(tr("Agents that are connected now stop working until they reconnect.").into_owned()))
                        .child(
                            div()
                                .flex()
                                .gap(px(8.))
                                .child(button("regenerate-no", tr("Cancel").into_owned(), Look::Outline, true, None, t, confirming(false)))
                                .child(button("regenerate-yes", tr("Regenerate").into_owned(), Look::Danger, true, None, t, on(regenerate))),
                        )
                })),
        )
        .child(
            block()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(heading(tr("Agent activity").into_owned()))
                        .child(button("agents-clear", tr("Clear").into_owned(), Look::Outline, !a.activity.is_empty(), None, t, on(clear))),
                )
                .child(
                    block()
                        .p(px(8.))
                        .bg(t.card)
                        .border_1()
                        .border_color(t.border_hairline)
                        .rounded(theme::RADIUS_LG)
                        .children(a.activity.is_empty().then(|| note(tr("No agent activity yet.").into_owned(), t)))
                        .children(a.activity.iter().map(|line| div().text_size(px(13.)).child(line.clone()))),
                ),
        )
        .into_any_element()
}
