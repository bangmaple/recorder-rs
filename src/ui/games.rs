//! Slint's side of the Games page (`recorder::app::games`): the row models, the timers and the callbacks.
use crate::{App, GameRow, GameTile};
use super::record::Ctx;
use recorder::app::games::{self as core, Action, Controller, Env, GamesEvent, Tile, TimerId, Timers};
pub use recorder::app::games::{cancel_sync, status_game, GamesDeps};
// what the tests (the whole page over a real window) name through `super::*`
#[cfg(test)]
use recorder::app::games::*;
#[cfg(test)]
use recorder::games::{art, net::Fetch, run::{self, RunSources}, Game, Library, Scan, Source};
#[cfg(test)]
use recorder::settings::GameDbChoice;
#[cfg(test)]
use std::collections::BTreeSet;
#[cfg(test)]
use std::path::PathBuf;
#[cfg(test)]
use std::sync::mpsc::channel;
#[cfg(test)]
use std::sync::atomic::{AtomicBool, AtomicUsize};
#[cfg(test)]
use std::sync::Mutex;
use recorder::games::GameKey;
use slint::{ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, Timer, TimerMode, VecModel};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
#[cfg(test)]
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const PAGE: i32 = 8;

struct SlintTimers {
    weak: slint::Weak<App>,
    debounce: Rc<Timer>,
    cols: Rc<Timer>,
    poll: Rc<Timer>,
    arm: Rc<Timer>,
}

impl SlintTimers {
    fn get(&self, id: TimerId) -> &Timer {
        match id {
            TimerId::Debounce => &self.debounce,
            TimerId::Cols => &self.cols,
            TimerId::Poll => &self.poll,
            TimerId::Arm => &self.arm,
        }
    }
}

impl Timers for SlintTimers {
    fn start(&self, id: TimerId, after: Duration, repeat: bool) {
        let w = self.weak.clone();
        let mode = if repeat { TimerMode::Repeated } else { TimerMode::SingleShot };
        self.get(id).start(mode, after, move || {
            if let Some(ui) = w.upgrade() {
                event(&ui, GamesEvent::Timer(id));
            }
        });
    }
    fn stop(&self, id: TimerId) {
        self.get(id).stop();
    }
}

// the tests look at the timers
#[cfg_attr(not(test), allow(dead_code))]
struct State {
    core: Controller<Image>,
    rows_model: Rc<VecModel<GameRow>>,
    row_models: Vec<Rc<VecModel<GameTile>>>,
    debounce: Rc<Timer>,
    cols_timer: Rc<Timer>,
    poll: Rc<Timer>,
}

impl std::ops::Deref for State {
    type Target = Controller<Image>;
    fn deref(&self) -> &Controller<Image> {
        &self.core
    }
}

impl std::ops::DerefMut for State {
    fn deref_mut(&mut self) -> &mut Controller<Image> {
        &mut self.core
    }
}

thread_local! {
    static STATE: RefCell<Option<Rc<RefCell<State>>>> = const { RefCell::new(None) };
}

fn state() -> Option<Rc<RefCell<State>>> {
    STATE.with(|s| s.borrow().clone())
}

/// Owns the page's workers; dropping it cancels a running scan and stops the workers.
pub struct GamesHandle {
    st: Rc<RefCell<State>>,
}

impl Drop for GamesHandle {
    fn drop(&mut self) {
        // the thread-local would keep the state, and with it the job sender, alive: the picture workers never end
        let _ = STATE.try_with(|s| {
            let mut s = s.borrow_mut();
            if s.as_ref().is_some_and(|x| Rc::ptr_eq(x, &self.st)) {
                *s = None;
            }
        });
    }
}

impl GamesHandle {
    /// True when no library command and no picture job is in flight (tests pump until this holds).
    #[cfg(test)]
    fn idle(&self) -> bool {
        let st = self.st.borrow();
        st.lib_pending.load(Ordering::SeqCst) == 0 && st.job_pending.load(Ordering::SeqCst) == 0
    }
    /// When the user last pressed Play (the run-detection poll window starts here).
    #[allow(dead_code)]
    pub fn last_launch(&self) -> Option<Instant> {
        self.st.borrow().last_launch
    }
    #[allow(dead_code)]
    pub fn running(&self) -> BTreeMap<GameKey, Vec<u32>> {
        self.st.borrow().running.clone()
    }
}

fn image(w: u32, h: u32, data: Vec<u8>) -> Image {
    Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&data, w, h))
}

fn game_tile(t: &Tile<Image>) -> GameTile {
    GameTile {
        idx: t.idx,
        key: t.key.as_str().into(),
        title: t.title.as_str().into(),
        source: t.source.into(),
        poster: t.poster.clone().unwrap_or_default(),
        has_poster: t.poster.is_some(),
        icon: t.icon.clone().unwrap_or_default(),
        live: t.live,
        recording: t.recording,
        hidden: t.hidden,
        tint: t.tint,
        letter: t.letter.as_str().into(),
    }
}

/// Draws what the controller changed.
fn apply(ui: &App, st: &mut State) {
    let changes = st.core.take_changes();
    drop(st.core.take_evicted());
    if changes.rows {
        st.row_models = st.core.rows.iter().map(|r| Rc::new(VecModel::from(r.iter().map(game_tile).collect::<Vec<_>>()))).collect();
        st.rows_model.set_vec(st.row_models.iter().map(|m| GameRow { tiles: ModelRc::from(m.clone()) }).collect::<Vec<_>>());
        ui.set_games_count(st.core.shown.len() as i32);
        ui.set_games_focus(st.core.focus);
    } else {
        for (r, c) in changes.tiles {
            st.row_models[r].set_row_data(c, game_tile(&st.core.rows[r][c]));
        }
    }
    let c = &st.core;
    if changes.hero {
        ui.set_games_hero(c.hero.as_ref().map(game_tile).unwrap_or_default());
        ui.set_games_hero_art(c.hero_art.clone().unwrap_or_default());
    }
    if changes.rows {
        ui.set_games_total(c.total);
    }
    if changes.loading {
        ui.set_games_loading(c.loading);
    }
    if changes.status {
        ui.set_games_status(c.status.as_str().into());
    }
    if changes.db_mode {
        ui.set_game_db_mode(c.db_mode);
    }
    if changes.sync_running {
        ui.set_game_sync_running(c.sync_running);
    }
    if changes.hint {
        if let Some(h) = &c.hint {
            ui.set_game_hint_text(h.as_str().into());
        }
        ui.set_game_hint_visible(c.hint.is_some());
    }
    if changes.armed {
        ui.set_game_sync_armed(c.sync_armed);
    }
    if changes.dialog {
        if let Some((title, detail)) = &c.sync_dialog {
            ui.set_game_sync_title(title.as_str().into());
            ui.set_game_sync_detail(detail.as_str().into());
        }
        ui.set_game_sync_open(c.sync_dialog.is_some());
    }
}

/// Runs `f` with the controller and what the window says now, then draws; callbacks and landed results go through
/// here. None: there is no page, or it is busy (a callback from inside another one).
fn with<R>(ui: &App, f: impl FnOnce(&mut Controller<Image>, &mut Env) -> R) -> Option<R> {
    let st = state()?;
    let mut s = st.try_borrow_mut().ok()?;
    let path = s.deps.settings_path.clone();
    let mut db = super::settings::game_db();
    let save = |g| super::settings::update_game_db(ui, &path, |x| *x = g).map(drop);
    let mut env = Env {
        page_shown: ui.get_page() == PAGE,
        minimized: super::visible::is_minimized(),
        busy: ui.get_busy(),
        recording: ui.get_recording(),
        cols: ui.get_games_cols().max(1) as usize,
        db: &mut db,
        save_db: &save,
    };
    let r = f(&mut s.core, &mut env);
    apply(ui, &mut s);
    Some(r)
}

const NOT_READY: &str = core::REC_NOT_READY;

/// A worker result or a fired timer.
fn event(ui: &App, ev: GamesEvent) {
    match ev {
        // not under the page's borrow: the start reports back through `recording_changed`
        GamesEvent::Record(found) => {
            if let Some(s) = core::start_found(ui, found) {
                if with(ui, |st, _| st.say(s.clone())).is_none() {
                    ui.set_games_status(s.into());
                }
            }
        }
        ev @ GamesEvent::Picked { .. } => match with(ui, |st, env| st.on_event(env, ev)) {
            Some(Some(Action::Hint)) => {
                super::set_status(ui, recorder::i18n::tr(core::GAME_HINT).into_owned());
                ui.set_page(PAGE);
            }
            Some(Some(Action::ShowPage)) => ui.set_page(PAGE),
            Some(None) => {}
            None => {
                ui.set_page(PAGE);
                super::set_status(ui, recorder::i18n::tr(NOT_READY).into_owned());
            }
        },
        ev => {
            with(ui, |st, env| st.on_event(env, ev));
        }
    }
}

pub fn wire(ui: &App, ctx: &Ctx) -> GamesHandle {
    wire_with(ui, GamesDeps::real(), ctx.clone())
}

pub fn wire_with(ui: &App, deps: GamesDeps, ctx: Ctx) -> GamesHandle {
    let rows_model = Rc::new(VecModel::<GameRow>::default());
    ui.set_games_rows(ModelRc::from(rows_model.clone()));
    let (debounce, cols_timer, poll): (Rc<Timer>, Rc<Timer>, Rc<Timer>) = Default::default();
    let timers = SlintTimers { weak: ui.as_weak(), debounce: debounce.clone(), cols: cols_timer.clone(), poll: poll.clone(), arm: Default::default() };
    let weak = std::sync::Mutex::new(ui.as_weak());
    let post: core::Post = Arc::new(move |ev| {
        let weak = weak.lock().unwrap_or_else(|e| e.into_inner());
        weak.upgrade_in_event_loop(move |ui| event(&ui, ev)).is_ok()
    });
    let core = Controller::new(deps, ctx, post, Box::new(timers), image);
    let st = Rc::new(RefCell::new(State { core, rows_model, row_models: Vec::new(), debounce, cols_timer, poll }));
    STATE.with(|s| *s.borrow_mut() = Some(st.clone()));
    register(ui);
    GamesHandle { st }
}

/// Wires one callback without arguments to one controller call.
macro_rules! on {
    ($ui:ident, $cb:ident, |$st:ident, $env:ident| $body:expr) => {{
        let w = $ui.as_weak();
        $ui.$cb(move || {
            if let Some(ui) = w.upgrade() {
                with(&ui, |$st, $env| $body);
            }
        });
    }};
}

fn register(ui: &App) {
    on!(ui, on_games_page_shown, |st, env| st.shown(env));
    on!(ui, on_games_rescan, |st, _env| st.rescan());
    on!(ui, on_game_sync_now, |st, env| st.sync_now(env));
    on!(ui, on_game_sync_later, |st, env| st.sync_later(env));
    on!(ui, on_game_sync_never, |st, env| st.sync_never(env));
    on!(ui, on_game_hint_update, |st, env| st.hint_update(env));
    on!(ui, on_game_hint_dismiss, |st, env| st.hint_dismiss(env));
    on!(ui, on_game_db_update, |st, env| st.db_update(env));
    on!(ui, on_game_db_change, |st, env| st.db_change(env));
    let w = ui.as_weak();
    ui.on_games_search_changed(move |q| {
        if let Some(ui) = w.upgrade() {
            with(&ui, |st, _| st.search(q.to_string()));
        }
    });
    let w = ui.as_weak();
    ui.on_games_show_hidden_changed(move |on| {
        if let Some(ui) = w.upgrade() {
            with(&ui, |st, env| st.set_show_hidden(env, on));
        }
    });
    let w = ui.as_weak();
    ui.on_games_viewport(move |first, last| {
        if let Some(ui) = w.upgrade() {
            with(&ui, |st, env| st.viewport(env, first.max(0) as usize, last.max(0) as usize));
        }
    });
    let w = ui.as_weak();
    ui.on_games_focus_changed(move |i| {
        if let Some(ui) = w.upgrade() {
            with(&ui, |st, env| st.set_focus(env, i));
        }
    });
    let w = ui.as_weak();
    ui.on_games_play(move |k| {
        if let Some(ui) = w.upgrade() {
            with(&ui, |st, env| st.play(env, k.as_str()));
        }
    });
    let w = ui.as_weak();
    ui.on_games_record(move |k| {
        if let Some(ui) = w.upgrade() {
            with(&ui, |st, _| st.record(&ui, k.as_str()));
        }
    });
    let w = ui.as_weak();
    ui.on_games_hide(move |k, hide| {
        if let Some(ui) = w.upgrade() {
            with(&ui, |st, env| st.hide(env, k.as_str(), hide));
        }
    });
}

/// REC in Game mode: one process snapshot on a worker (no polling), then the Record path of the Games page.
pub fn record_running(ui: &App) {
    let started = state().and_then(|s| s.try_borrow().ok().map(|s| s.record_running()));
    match started {
        None => super::set_status(ui, recorder::i18n::tr(NOT_READY).into_owned()),
        Some(false) => super::set_status(ui, recorder::i18n::tr(core::REC_FAILED).into_owned()),
        Some(true) => {}
    }
}

/// A game recording started or ended: the badge and the hero button follow, and the poll stops or resumes.
pub fn recording_changed(ui: &App, key: Option<GameKey>) {
    with(ui, |st, env| st.recording_changed(env, key));
}

/// The page, the window or the launch window changed: start or stop the poll.
pub fn reevaluate(ui: &App) {
    with(ui, |st, env| st.reevaluate(env));
}

/// Games that run now: key, title and process ids (what the agent status and a recording need).
#[allow(dead_code)]
pub fn running_games() -> Vec<(GameKey, String, Vec<u32>)> {
    state().map(|s| s.borrow().running_games()).unwrap_or_default()
}

/// The tests feed worker results and timer ticks in by hand.
#[cfg(test)]
fn tick(ui: &App) {
    event(ui, GamesEvent::Timer(TimerId::Poll));
}

#[cfg(test)]
fn on_decoded(ui: &App, gen: u64, key: GameKey, kind: Kind, px: Option<(u32, u32, Vec<u8>)>) {
    event(ui, GamesEvent::Decoded(gen, key, kind, px));
}

#[cfg(test)]
fn on_snapshot(ui: &App, snap: Snapshot) {
    event(ui, GamesEvent::Snapshot(snap));
}

#[cfg(test)]
pub fn poll_timer_running() -> bool {
    state().is_some_and(|s| s.borrow().poll.running())
}

#[cfg(test)]
#[path = "games_tests.rs"]
mod tests;
