//! The Updates card of the General page over the shared `Updater`. This front end ships with the updater disabled:
//! the release asset is the Slint app's exe.

use recorder::i18n::{tr};
use std::{
    sync::Arc,
    time::Duration,
};

use chrono::Utc;
use gpui::{
    div, prelude::FluentBuilder as _, px, relative, App, Context, Entity, InteractiveElement,
    ParentElement, Styled, Task,
};
use recorder::app::{
    errlog,
    update::{busy_reason, deps_for, relaunch_after_exit, spawn_thread, Activity, Deps, Spawn, Updater, CLEANUP_DELAY},
};
use recorder::update::{
    card::{notes_url_openable, CardModel},
    cleanup_stale, DetachedRelauncher, Relauncher,
};

use crate::{
    modal::{act, button, Look},
    state::AppState,
    theme::Tokens,
    widgets::{setting_row, toggle},
};

const TICK: Duration = Duration::from_millis(250);

pub struct UpdateUi {
    /// Taken by `start`; tests put fakes here before that.
    pub deps: Option<Deps>,
    pub spawn: Spawn,
    pub open: fn(&str),
    pub relauncher: Arc<dyn Relauncher>,
    pub core: Option<Arc<Updater>>,
    pub model: Option<CardModel>,
    timers: Vec<Task<()>>,
}

/// The released repository and key; tests get the disabled updater so they never reach the network.
pub fn production_deps() -> Deps {
    if cfg!(test) {
        deps_for("", "")
    } else {
        deps_for(recorder::update::UPDATE_REPO, recorder::update::UPDATE_PUBKEY)
    }
}

fn open_notes(url: &str) {
    // called from the click handler: `open_url` does not block or pump messages there
    if let Err(e) = recorder::platform::open::open_url(url) {
        eprintln!("Could not open the release notes: {e}");
    }
}

impl Default for UpdateUi {
    fn default() -> Self {
        UpdateUi {
            deps: None,
            spawn: spawn_thread,
            open: open_notes,
            relauncher: Arc::new(DetachedRelauncher),
            core: None,
            model: None,
            timers: Vec::new(),
        }
    }
}

fn activity(s: &AppState) -> Activity {
    Activity {
        recording: s.recording || s.busy,
        exporting: s.ed.export.view.exporting,
        agent_job: s.agent_job_running(),
        model_download: s.downloads.job().is_some(),
        transcript: s.transcriber.is_running() || s.transcriber.queued() > 0,
        workflow: s.runner.busy(),
    }
}

impl AppState {
    /// Repaints the card from the updater, saves its keys and quits once an update is installed.
    pub fn update_refresh(&mut self, cx: &mut Context<Self>) {
        let Some(core) = self.update.core.clone() else { return };
        let card = core.refresh(&self.store.update_keys, busy_reason(&activity(self)));
        // recording, exports and the editor wait while an update installs
        self.update_blocked = core.start_blocked();
        if self.update.model.as_ref() != Some(&card.model) {
            self.update.model = Some(card.model);
            cx.notify();
        }
        if let Some((last, backoff)) = card.save_keys {
            self.store.update_keys.last_update_check = last;
            self.store.update_keys.update_backoff_until = backoff;
            if let Err(e) = self.persist() {
                self.put_status(e);
            }
        }
        if card.quit {
            cx.quit();
        }
    }

    fn update_run(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&Updater, &AppState)) {
        let Some(core) = self.update.core.clone() else { return };
        f(&core, self);
        self.update_refresh(cx);
    }

    fn update_check(&mut self, cx: &mut Context<Self>) {
        self.update_run(cx, |u, _| u.check(true, || {}));
    }

    fn update_download(&mut self, cx: &mut Context<Self>) {
        self.update_run(cx, |u, _| u.download(|| {}));
    }

    fn update_install(&mut self, cx: &mut Context<Self>) {
        self.update_run(cx, |u, s| u.install(busy_reason(&activity(s)), || {}));
    }

    fn update_cancel(&mut self, cx: &mut Context<Self>) {
        self.update_run(cx, |u, _| u.cancel());
    }

    fn update_later(&mut self, cx: &mut Context<Self>) {
        let Some(version) = self.update.core.as_ref().and_then(|u| u.later()) else { return };
        self.store.update_keys.update_dismissed_version = version;
        if let Err(e) = self.persist() {
            self.put_status(e);
        }
        self.update_refresh(cx);
    }

    /// Cancels a running download at exit and removes the private temp folder.
    pub fn update_shutdown(&mut self) {
        if let Some(core) = &self.update.core {
            core.shutdown();
        }
    }

    /// Last step of quitting: starts the installed exe, when one was installed.
    pub fn update_relaunch(&mut self) {
        let Some(core) = &self.update.core else { return };
        relaunch_after_exit(core.take_relaunch(), &*self.update.relauncher, &core.deps.exe, errlog::record_next_start_message);
    }
}

/// Makes the updater, checks when a check is due and keeps the card fresh.
pub fn start(state: &Entity<AppState>, cx: &mut App) {
    state.update(cx, |s, cx| {
        let deps = s.update.deps.take().unwrap_or_else(production_deps);
        let enabled = deps.enabled;
        let exe = deps.exe.clone();
        let core = Updater::new(deps, s.update.spawn, &s.store.update_keys);
        s.update.core = Some(core.clone());
        s.update_refresh(cx);
        if !enabled {
            return;
        }
        if s.controls.auto_check_updates && core.auto_due(Utc::now()) && busy_reason(&activity(s)).is_none() {
            core.check(false, || {});
        }
        let refresh = cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(TICK).await;
            if this.update(cx, |this, cx| this.update_refresh(cx)).is_err() {
                break;
            }
        });
        let cleanup = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CLEANUP_DELAY).await;
            let _ = this.update(cx, |_, _| {
                if core.may_cleanup() {
                    cleanup_stale(&exe);
                }
            });
        });
        s.update.timers = vec![refresh, cleanup];
    });
}

/// The tr("Updates").into_owned() row: the state line, release notes, progress, the buttons and the automatic check.
pub fn update_card(state: &Entity<AppState>, s: &AppState, t: &Tokens) -> gpui::Div {
    let why = s.reasons.get(recorder::platform::caps::Capability::SelfUpdate).to_owned();
    let model = s.update.model.as_ref();
    let text = if why.is_empty() { model.map_or_else(String::new, |m| m.text.clone()) } else { why };
    let run = |f: fn(&mut AppState, &mut Context<AppState>)| {
        let state = state.clone();
        act(move |_, cx| state.update(cx, f))
    };
    let note = |text: String| div().min_w_0().text_size(px(13.)).text_color(t.muted_foreground).child(text);
    let column = div()
        .debug_selector(|| "update-card".into())
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .items_start()
        .gap(px(6.))
        .child(div().max_w_full().text_size(px(14.)).child(text));
    let Some(m) = model.filter(|m| !m.disabled) else {
        return setting_row(tr("Updates").into_owned(), column);
    };
    let state_for_auto = state.clone();
    let url = m.notes_url.clone();
    let open = s.update.open;
    let column = column
        // release notes are untrusted text from the network: plain text, wrapped and cut off
        .when(!m.notes.is_empty(), |d| {
            d.child(div().debug_selector(|| "update-notes".into()).w_full().max_h(px(80.)).overflow_hidden().child(note(m.notes.clone())))
        })
        .when(notes_url_openable(&url), |d| {
            let go = act(move |_, _| open(&url));
            d.child(button("update-link", tr("Release notes").into_owned(), Look::Outline, true, None, t, go))
        })
        .when(m.progress >= 0., |d| {
            d.child(
                div()
                    .debug_selector(|| "update-progress".into())
                    .w_full()
                    .h(px(6.))
                    .bg(t.surface_2)
                    .child(div().h_full().w(relative(m.progress)).bg(t.primary)),
            )
        })
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(8.))
                .when(m.cancel, |d| d.child(button("update-cancel", tr("Cancel").into_owned(), Look::Outline, true, None, t, run(AppState::update_cancel))))
                .when(!m.cancel && m.action != 0, |d| {
                    let (f, label): (fn(&mut AppState, &mut Context<AppState>), _) = match m.action {
                        1 => (AppState::update_check, m.button_text),
                        2 => (AppState::update_download, m.button_text),
                        _ => (AppState::update_install, m.button_text),
                    };
                    d.child(button("update-main", recorder::i18n::tr_known(label).into_owned(), Look::Primary, m.button_enabled, None, t, run(f)))
                })
                .when(m.later, |d| d.child(button("update-later", tr("Later").into_owned(), Look::Outline, true, None, t, run(AppState::update_later)))),
        )
        .when(!m.tooltip.is_empty(), |d| d.child(note(m.tooltip.clone())))
        .child(toggle("update-auto", s.controls.auto_check_updates, s.locked(), move |on, _, cx| {
            let on = *on;
            state_for_auto.update(cx, |s, cx| s.edit(cx, |c| c.auto_check_updates = on));
        })
        .label(tr("Check automatically").into_owned()));
    setting_row("Updates", column)
}
