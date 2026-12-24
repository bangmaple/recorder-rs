//! Slint's side of the updater (`recorder::app::update`): the General page card, what counts as busy, and the parts
//! only this front end has (saving the keys, opening the notes).

use crate::App;
use chrono::{DateTime, Utc};
use recorder::app::update::{self as core, Activity, Updater, CLEANUP_DELAY};
pub use recorder::app::update::{spawn_thread, Spawn};
#[cfg(test)]
pub use recorder::app::update::UPDATING;
use recorder::update::card::notes_url_openable;
use recorder::update::{self as up, Relauncher};
use slint::{ComponentHandle, Timer, TimerMode};
#[cfg(test)]
use std::cell::Cell;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

const TICK: Duration = Duration::from_millis(250);

#[derive(Clone)]
pub struct Deps {
    pub core: core::Deps,
    /// Writes settings.json (the update keys ride along).
    pub persist: fn(&App) -> Result<bool, String>,
    /// Opens a release-notes URL that passed `notes_url_openable`.
    pub open: fn(&App, String),
}

impl std::ops::Deref for Deps {
    type Target = core::Deps;
    fn deref(&self) -> &core::Deps {
        &self.core
    }
}

pub fn real_deps() -> Deps {
    // an OS whose updates come from the package manager gets the disabled card (no folder, thread or network);
    // its reason is shown by the card through `ui_caps`
    if matches!(recorder::platform::caps::support(recorder::platform::caps::Capability::SelfUpdate), recorder::platform::caps::Support::No(_)) {
        return deps_for("", "");
    }
    deps_for(up::UPDATE_REPO, up::UPDATE_PUBKEY)
}

/// Not configurable at runtime: only `real_deps` (the compiled constants) and tests call this.
fn deps_for(repo: &str, pubkey: &'static str) -> Deps {
    Deps { core: core::deps_for(repo, pubkey), persist: super::settings::persist_settings, open: open_notes }
}

fn open_notes(ui: &App, url: String) {
    super::videos::shell_off_ui(ui, move || {
        super::videos::shell_open_worker(Path::new(&url)).map_err(|c| format!("Could not open the release notes (ShellExecute code {c})"))
    });
}

struct Wired {
    core: Arc<Updater>,
    persist: fn(&App) -> Result<bool, String>,
    open: fn(&App, String),
}

impl std::ops::Deref for Wired {
    type Target = Updater;
    fn deref(&self) -> &Updater {
        &self.core
    }
}

thread_local! {
    static WIRED: RefCell<Option<Rc<Wired>>> = const { RefCell::new(None) };
}

#[cfg(test)]
thread_local! {
    static PENDING_FOR_TEST: Cell<bool> = const { Cell::new(false) };
}

fn wired() -> Option<Rc<Wired>> {
    WIRED.with(|w| w.borrow().clone())
}

/// UI thread: `Some(UPDATING)` while an update is installing or the app waits to restart.
pub fn start_blocked() -> Option<&'static str> {
    #[cfg(test)]
    if PENDING_FOR_TEST.with(Cell::get) {
        return Some(UPDATING);
    }
    wired().and_then(|w| w.core.start_blocked())
}

/// Why Install must wait, or None.
pub fn busy_for_update(ui: &App) -> Option<&'static str> {
    core::busy_reason(&Activity {
        recording: ui.get_recording() || ui.get_busy(),
        exporting: ui.get_exporting(),
        agent_job: super::mcp::agent_job_running(),
        model_download: ui.get_sub_downloading(),
        transcript: super::transcript::running() || super::transcript::queued(),
        workflow: false,
    })
}

/// UI thread: paints the card, saves changed update keys and quits the event loop once the update is installed.
fn refresh(ui: &App) {
    let Some(w) = wired() else { return };
    let card = w.core.refresh(&super::settings::update_keys(), busy_for_update(ui));
    let c = card.model;
    ui.set_update_disabled(c.disabled);
    ui.set_update_text(c.text.into());
    ui.set_update_notes(c.notes.into());
    ui.set_update_notes_url(c.notes_url.into());
    ui.set_update_action(c.action);
    ui.set_update_progress(c.progress);
    ui.set_update_busy(!c.button_enabled);
    if !c.tooltip.is_empty() {
        ui.set_update_busy_reason(c.tooltip.into());
    }
    if let Some((last, backoff)) = card.save_keys {
        super::settings::set_update_keys(|k| {
            k.last_update_check = last;
            k.update_backoff_until = backoff;
        });
        let _ = (w.persist)(ui);
    }
    if card.quit {
        let _ = slint::quit_event_loop();
    }
}

/// The "post a repaint" callback a worker runs when it is done.
fn repaint(ui: &App) -> impl FnOnce() + Send + 'static {
    let weak = ui.as_weak();
    move || {
        let _ = weak.upgrade_in_event_loop(|ui| refresh(&ui));
    }
}

fn check(ui: &App, w: &Wired, manual: bool) {
    w.core.check(manual, repaint(ui));
    refresh(ui);
}

/// Wires the card. Disabled: the fixed text only, no callbacks, no thread, no network. Otherwise the auto-check
/// runs when it is due (never downloads); the returned timer repaints the card and must live as long as the UI.
pub fn wire(ui: &App, deps: Deps, spawn: Spawn, now: DateTime<Utc>) -> Option<Timer> {
    let enabled = deps.enabled;
    let core = Updater::new(deps.core, spawn, &super::settings::update_keys());
    let w = Rc::new(Wired { core, persist: deps.persist, open: deps.open });
    WIRED.with(|x| *x.borrow_mut() = Some(w.clone()));
    refresh(ui);
    if !enabled {
        return None;
    }
    let weak = ui.as_weak();
    let on = move |f: fn(&App, &Wired)| {
        let weak = weak.clone();
        move || {
            if let (Some(ui), Some(w)) = (weak.upgrade(), wired()) {
                f(&ui, &w);
            }
        }
    };
    ui.on_update_check(on(|ui, w| check(ui, w, true)));
    ui.on_update_download(on(|ui, w| {
        w.core.download(repaint(ui));
        refresh(ui);
    }));
    ui.on_update_install(on(|ui, w| {
        w.core.install(busy_for_update(ui), repaint(ui));
        refresh(ui);
    }));
    ui.on_update_cancel(on(|ui, w| {
        w.core.cancel();
        refresh(ui);
    }));
    ui.on_update_later(on(|ui, w| {
        if let Some(ver) = w.core.later() {
            super::settings::set_update_keys(|k| k.update_dismissed_version = ver);
            let _ = (w.persist)(ui);
            refresh(ui);
        }
    }));
    ui.on_open_notes(on(|ui, w| {
        let url = ui.get_update_notes_url().to_string();
        if notes_url_openable(&url) {
            (w.open)(ui, url);
        }
    }));
    if ui.get_auto_check_updates() && w.core.auto_due(now) && busy_for_update(ui).is_none() {
        check(ui, &w, false);
    }
    let timer = Timer::default();
    let weak = ui.as_weak();
    timer.start(TimerMode::Repeated, TICK, move || {
        if let Some(ui) = weak.upgrade() {
            refresh(&ui);
        }
    });
    Some(timer)
}

/// Deletes stale files of earlier updates after `CLEANUP_DELAY`, unless one of this run is staged.
pub fn schedule_cleanup(exe: PathBuf, after: impl FnOnce(Duration, Box<dyn FnOnce()>)) {
    after(
        CLEANUP_DELAY,
        Box::new(move || {
            if wired().is_none_or(|w| w.core.may_cleanup()) {
                up::cleanup_stale(&exe);
            }
        }),
    );
}

/// App exit: see `Updater::shutdown`.
pub fn shutdown() {
    if let Some(w) = wired() {
        w.core.shutdown();
    }
}

/// True once after a successful install (UI thread); `main` reads it after the normal shutdown.
pub fn take_relaunch() -> bool {
    wired().is_some_and(|w| w.core.take_relaunch())
}

/// Last step of `main`: see `app::update::relaunch_after_exit`.
pub fn relaunch_after_exit(r: &dyn Relauncher, exe: &Path, record: impl FnOnce(&str)) -> bool {
    core::relaunch_after_exit(take_relaunch(), r, exe, record)
}

#[cfg(test)]
pub fn set_pending_for_test(on: bool) {
    PENDING_FOR_TEST.with(|p| p.set(on));
}

#[cfg(test)]
mod tests;
