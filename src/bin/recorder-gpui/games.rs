//! The Games page's state around the shared `Controller`: its events, timers and the settings keys it saves.

use std::{
    cell::RefCell,
    rc::Rc,
    sync::{Arc, Mutex},
    time::Duration,
};

use gpui::{App, Context, Entity, RenderImage, Task};
use recorder::app::games::{
    self as core, Action, Controller, Env, GamesDeps, GamesEvent, TimerId, Timers,
};
use recorder::app::settings::GameDb;
use recorder::games::GameKey;
use recorder::platform::caps::Capability;

use crate::{
    host::{self, Msg},
    state::{AppState, Page},
};

pub type Art = Arc<RenderImage>;
type Requests = Rc<RefCell<Vec<(TimerId, Option<(Duration, bool)>)>>>;

/// The controller asks for timers in the middle of a call; they are started after it.
struct Queue(Requests);

impl Timers for Queue {
    fn start(&self, id: TimerId, after: Duration, repeat: bool) {
        self.0.borrow_mut().push((id, Some((after, repeat))));
    }
    fn stop(&self, id: TimerId) {
        self.0.borrow_mut().push((id, None));
    }
}

pub struct Games {
    pub core: Option<Controller<Art>>,
    /// Taken when the controller is made; tests put fakes here before that.
    pub deps: Option<GamesDeps>,
    requests: Requests,
    timers: [Option<Task<()>>; 4],
    /// Tiles per row and visible rows, as the page measured them.
    pub cols: usize,
    /// What the workflow said about the recorded game, waiting for the context.
    pub recorded: Option<Option<GameKey>>,
}

impl Default for Games {
    fn default() -> Self {
        Games {
            core: None,
            deps: None,
            requests: Default::default(),
            timers: Default::default(),
            cols: 1,
            recorded: None,
        }
    }
}

/// gpui wants BGRA.
fn art(width: u32, height: u32, mut px: Vec<u8>) -> Art {
    px.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p.swap(0, 2));
    let buffer = image::RgbaImage::from_raw(width, height, px).unwrap_or_else(|| image::RgbaImage::new(1, 1));
    Arc::new(RenderImage::new(vec![image::Frame::new(buffer)]))
}

impl AppState {
    /// The controller, made on the first use.
    pub fn games_core(&mut self) -> &mut Controller<Art> {
        let Games { core, deps, requests, .. } = &mut self.games;
        let (jobs, ctx) = (&self.jobs, &self.rec);
        core.get_or_insert_with(|| {
            let jobs = Mutex::new(jobs.clone());
            let post: core::Post = Arc::new(move |ev| {
                jobs.lock().unwrap_or_else(|e| e.into_inner()).send(Msg::Games(ev)).is_ok()
            });
            let deps = deps.take().unwrap_or_else(GamesDeps::real);
            Controller::new(deps, ctx.clone(), post, Box::new(Queue(requests.clone())), art)
        })
    }

    pub fn games_page_shown(&self) -> bool {
        self.showing(Page::Games)
            && self.reasons.get(Capability::GameLibrary).is_empty()
            && !(self.tray && self.window.is_none())
    }

    /// Feeds the controller, then saves, starts timers and frees pictures as it asked.
    pub fn games<R>(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Controller<Art>, &mut Env) -> R) -> R {
        let mut db = self.store.game_db;
        let saved: RefCell<Option<GameDb>> = RefCell::new(None);
        let save = |g: GameDb| {
            *saved.borrow_mut() = Some(g);
            Ok(())
        };
        let (page_shown, busy, recording, cols) = (self.games_page_shown(), self.busy, self.recording, self.games.cols);
        let minimized = self.window_hidden;
        let mut env = Env { page_shown, minimized, busy, recording, cols, db: &mut db, save_db: &save };
        let result = f(self.games_core(), &mut env);
        if let Some(g) = saved.take() {
            self.store.game_db = g;
            if self.persist().is_err() {
                self.games_core().say(core::SETTINGS_FAILED);
            }
        }
        for (id, request) in self.games.requests.take() {
            self.games.timers[id as usize] = request.map(|(after, repeat)| {
                cx.spawn(async move |this, cx| loop {
                    cx.background_executor().timer(after).await;
                    let fired = this.update(cx, |this, cx| this.games_event(GamesEvent::Timer(id), cx));
                    if fired.is_err() || !repeat {
                        break;
                    }
                })
            });
        }
        for old in self.games_core().take_evicted() {
            cx.drop_image(old, None);
        }
        // every view reads the controller itself
        let changes = self.games_core().take_changes();
        if changes.rows
            || !changes.tiles.is_empty()
            || changes.hero
            || changes.status
            || changes.loading
            || changes.hint
            || changes.dialog
            || changes.armed
            || changes.sync_running
            || changes.db_mode
        {
            cx.notify();
        }
        result
    }

    /// What a worker or a timer reported. `Record` is not for here: it goes to `start_found`.
    pub fn games_event(&mut self, ev: GamesEvent, cx: &mut Context<Self>) {
        let hint = match self.games(cx, |g, env| g.on_event(env, ev)) {
            Some(Action::Hint) => true,
            Some(Action::ShowPage) => false,
            None => return,
        };
        if hint {
            self.set_status(recorder::i18n::tr(core::GAME_HINT).into_owned(), cx);
        }
        self.page = Page::Games;
        cx.notify();
    }
}

pub fn deliver(state: &Entity<AppState>, ev: GamesEvent, cx: &mut App) {
    match ev {
        // the controller is not borrowed here: a start reports back through `games_changed`
        GamesEvent::Record(found) => {
            host::with_host(state, cx, |h, _| {
                if let Some(line) = core::start_found(h, found) {
                    h.0.borrow_mut().games_core().say(line);
                }
            });
        }
        ev => state.update(cx, |s, cx| s.games_event(ev, cx)),
    }
}

/// Tells the controller when the page comes and goes and when the recording state changes.
pub fn start(state: &Entity<AppState>, cx: &mut App) {
    let mut seen = (false, false, false, false);
    cx.observe(state, move |state, cx| {
        let s = state.read(cx);
        let now = (s.games_page_shown(), s.recording, s.busy, s.window_hidden);
        if now == seen {
            return;
        }
        let entered = now.0 && !seen.0;
        seen = now;
        state.update(cx, |s, cx| {
            if entered {
                s.games(cx, |g, env| g.shown(env));
            }
            if s.games.core.is_some() {
                s.games(cx, |g, env| g.reevaluate(env));
            }
        });
    })
    .detach();
}
