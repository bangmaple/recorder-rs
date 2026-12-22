//! The Games page (`ui/pages/games.slint`) and its first-visit art dialog.

use recorder::i18n::{tr, trf};
use gpui::{
    black, canvas, div, img, prelude::FluentBuilder as _, px, uniform_list, AnyElement, App, AppContext, ClickEvent,
    Context, Entity, FocusHandle, FontWeight, ImageSource, InteractiveElement, IntoElement, KeyDownEvent, ObjectFit,
    ParentElement, Render, ScrollStrategy, SharedString, StatefulInteractiveElement, Styled, StyledImage,
    Subscription, UniformListScrollHandle, Window,
};
use gpui_component::{
    input::{Input, InputEvent, InputState},
    tooltip::Tooltip,
};
use recorder::app::games::Tile;
use recorder::platform::caps::Capability;

use crate::{
    games::Art,
    host,
    modal::{self, act, button, face, Look},
    state::AppState,
    theme::{self, Tokens},
    widgets::toggle,
};

const GAP: f32 = 12.;
const INSET: f32 = 4.;
/// From this window width on the tiles are large.
const WIDE: f32 = 900.;

fn tile_size(wide: bool) -> (f32, f32) {
    if wide {
        (120., 180.)
    } else {
        (80., 120.)
    }
}

pub struct GamesPage {
    state: Entity<AppState>,
    pub grid: FocusHandle,
    pub search: Entity<InputState>,
    scroll: UniformListScrollHandle,
    /// Rows that fit the list, for PageUp and PageDown.
    page_rows: usize,
    /// The language the placeholder was set in.
    shown_lang: recorder::i18n::Lang,
    /// The rows last reported to the controller.
    reported: Option<(usize, usize, usize)>,
    _subscriptions: Vec<Subscription>,
}

impl GamesPage {
    pub fn new(state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> GamesPage {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Search games").into_owned()));
        let typed = cx.subscribe_in(&search, window, |this: &mut Self, input, event: &InputEvent, window, cx| match event {
            InputEvent::Change => {
                let q = input.read(cx).value().to_string();
                this.state.update(cx, |s, cx| s.games(cx, |g, _| g.search(q)));
            }
            InputEvent::PressEnter { .. } => window.focus(&this.grid, cx),
            _ => {}
        });
        let observe = cx.observe(&state, |_, _, cx| cx.notify());
        GamesPage {
            state,
            grid: cx.focus_handle().tab_stop(true),
            search,
            scroll: UniformListScrollHandle::new(),
            shown_lang: recorder::i18n::lang(),
            page_rows: 1,
            reported: None,
            _subscriptions: vec![typed, observe],
        }
    }

    /// The list's size and scroll position became known: the columns and the rows whose pictures are wanted.
    fn measured(&mut self, width: f32, height: f32, wide: bool, cx: &mut Context<Self>) {
        let (tile_w, tile_h) = tile_size(wide);
        let cols = (((width - INSET + GAP) / (tile_w + GAP)).floor() as usize).max(1);
        let row = tile_h + GAP;
        let top = -f32::from(self.scroll.0.borrow().base_handle.offset().y);
        let first = (top / row).floor().max(0.) as usize;
        let last = (((top + height) / row).ceil() as usize).saturating_sub(1).max(first);
        self.page_rows = ((height / row).floor() as usize).saturating_sub(1).max(1);
        let rows = self.state.read(cx).games.core.as_ref().map_or(0, |g| g.rows.len());
        let stale = self.reported != Some((cols, first, last)) || rows == 0;
        if !stale {
            return;
        }
        self.reported = Some((cols, first, last));
        let state = self.state.clone();
        cx.defer(move |cx| {
            state.update(cx, |s, cx| {
                s.games.cols = cols;
                s.games(cx, |g, env| g.viewport(env, first, last));
            })
        });
    }

    fn move_to(&mut self, to: isize, cx: &mut Context<Self>) {
        let Some((count, chunk)) = self.state.read(cx).games.core.as_ref().map(|g| (g.shown.len(), g.chunk.max(1))) else {
            return;
        };
        if count == 0 {
            return;
        }
        let to = to.clamp(0, count as isize - 1) as usize;
        self.scroll.scroll_to_item(to / chunk, ScrollStrategy::Nearest);
        self.state.update(cx, |s, cx| {
            s.games(cx, |g, env| g.set_focus(env, to as i32));
            cx.notify();
        });
    }

    fn key(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(g) = self.state.read(cx).games.core.as_ref() else {
            return false;
        };
        let (at, cols, query) = (g.focus as isize, g.chunk.max(1) as isize, !g.query.is_empty());
        let (count, page) = (g.shown.len() as isize, self.page_rows as isize * cols);
        match key {
            "/" => self.search.update(cx, |s, cx| s.focus(window, cx)),
            "escape" if query => {
                self.search.update(cx, |s, cx| s.set_value("", window, cx));
                self.state.update(cx, |s, cx| s.games(cx, |g, _| g.search(String::new())));
            }
            _ if count == 0 => return false,
            "right" => self.move_to(at + 1, cx),
            "left" => self.move_to(at - 1, cx),
            "down" => self.move_to(at + cols, cx),
            "up" => self.move_to(at - cols, cx),
            "home" => self.move_to(0, cx),
            "end" => self.move_to(count - 1, cx),
            "pagedown" => self.move_to(at + page, cx),
            "pageup" => self.move_to(at - page, cx),
            "enter" => {
                let focused = tiles(g).find(|t| t.idx as isize == at).map(|t| t.key.clone());
                if let Some(key) = focused {
                    self.state.update(cx, |s, cx| s.games(cx, |g, env| g.play(env, &key)));
                }
            }
            _ => return false,
        }
        true
    }
}

fn tiles(g: &recorder::app::games::Controller<Art>) -> impl Iterator<Item = &Tile<Art>> {
    g.rows.iter().flatten()
}

fn tint(i: i32, t: &Tokens) -> gpui::Rgba {
    [t.info, t.rec, t.primary, t.ring, t.destructive, t.muted_foreground][i.rem_euclid(6) as usize]
}

fn picture(art: &Art) -> gpui::Img {
    img(ImageSource::Render(art.clone())).size_full().object_fit(ObjectFit::Cover)
}

fn badge(text: impl Into<SharedString>, t: &Tokens) -> gpui::Div {
    div().px(px(5.)).rounded(px(4.)).bg(t.rec).text_color(t.on_accent).text_size(px(10.)).font_weight(FontWeight::BOLD).child(text.into())
}

fn tile(tile: &Tile<Art>, wide: bool, focused: bool, state: &Entity<AppState>, grid: &FocusHandle, t: &Tokens) -> impl IntoElement {
    let (w, h) = tile_size(wide);
    let (state, grid, idx) = (state.clone(), grid.clone(), tile.idx);
    let hint: SharedString = format!("{}, {}", tile.title, tile.source).into();
    div()
        .id(("game-tile", idx as usize))
        .debug_selector(move || format!("game-tile-{idx}"))
        .relative()
        .flex_none()
        .w(px(w))
        .h(px(h))
        .overflow_hidden()
        .rounded(theme::RADIUS_MD)
        .border_2()
        .border_color(if focused { t.ring } else { t.border_hairline })
        .cursor_pointer()
        .tooltip(move |window, cx| {
            let hint = hint.clone();
            Tooltip::element(move |_, _| div().child(hint.clone())).build(window, cx)
        })
        .on_click(move |_, window, cx| {
            window.focus(&grid, cx);
            state.update(cx, |s, cx| {
                s.games(cx, |g, env| g.set_focus(env, idx));
                cx.notify();
            });
        })
        .map(|d| match &tile.poster {
            Some(art) => d.child(picture(art)),
            None => d.child(
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(6.))
                    .p(px(4.))
                    .bg(tint(tile.tint, t))
                    .text_color(t.on_accent)
                    .map(|d| match &tile.icon {
                        Some(icon) => d.child(div().size(px(w / 2.)).child(picture(icon))),
                        None => d.child(div().text_size(px(28.)).child(tile.letter.clone())),
                    })
                    .child(div().text_size(px(11.)).text_center().line_clamp(2).child(tile.title.clone())),
            ),
        })
        .when(tile.live, |d| d.child(div().absolute().top(px(4.)).left(px(4.)).child(badge(if tile.recording { "REC" } else { "LIVE" }, t))))
        .when(tile.hidden, |d| d.child(div().absolute().bottom(px(4.)).left(px(4.)).child(badge(tr("Hidden").into_owned(), t))))
}

fn hero(state: &Entity<AppState>, s: &AppState, wide: bool, t: &Tokens) -> Option<AnyElement> {
    let g = s.games.core.as_ref()?;
    let game = g.hero.as_ref().filter(|_| g.total > 0)?;
    let (key, live, recording, hidden) = (game.key.clone(), game.live, game.recording, game.hidden);
    let art = g.hero_art.clone().or_else(|| game.poster.clone()).filter(|_| wide);
    let with_key = |f: fn(&mut AppState, &str, &mut Context<AppState>)| {
        let (state, key) = (state.clone(), key.clone());
        act(move |_, cx| state.update(cx, |s, cx| f(s, &key, cx)))
    };
    let record = {
        let (state, key) = (state.clone(), key.clone());
        act(move |_, cx: &mut App| {
            host::with_host(&state, cx, |h, _| {
                let mut s = h.0.borrow_mut();
                // the controller cannot be borrowed while it uses the host: it leaves the state for the call
                let Some(mut core) = s.games.core.take() else { return };
                drop(s);
                core.record(h, &key);
                h.0.borrow_mut().games.core = Some(core);
            });
        })
    };
    let source = if hidden { format!("{} · hidden", game.source) } else { game.source.to_string() };
    Some(
        div()
            .debug_selector(|| "game-hero".into())
            .relative()
            .flex()
            .flex_none()
            .h(px(if wide { 200. } else { 88. }))
            .overflow_hidden()
            .rounded(theme::RADIUS_LG)
            .bg(t.card)
            .children(art.map(|a| div().absolute().size_full().child(picture(&a)).child(div().absolute().top_0().size_full().bg(black().opacity(0.55)))))
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .gap(px(6.))
                    .p(px(12.))
                    .size_full()
                    .when(wide && g.hero_art.is_some(), |d| d.text_color(gpui::white()))
                    .child(div().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD).line_clamp(1).child(game.title.clone()))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .text_size(px(13.))
                            .child(source)
                            .when(live, |d| d.child(badge(if recording { "REC" } else { "LIVE" }, t))),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(8.))
                            .child(button("game-play", tr("Play").into_owned(), Look::Primary, !s.busy && !live, None, t, with_key(|s, k, cx| s.games(cx, |g, env| g.play(env, k)))))
                            .when(live, |d| d.child(button("game-record", if recording { tr("Stop").into_owned() } else { tr("Record").into_owned() }, Look::Danger, true, None, t, record)))
                            .child(button(
                                "game-hide",
                                if hidden { tr("Unhide").into_owned() } else { tr("Hide").into_owned() },
                                Look::Outline,
                                true,
                                None,
                                t,
                                if hidden { with_key(|s, k, cx| s.games(cx, |g, env| g.hide(env, k, false))) } else { with_key(|s, k, cx| s.games(cx, |g, env| g.hide(env, k, true))) },
                            )),
                    ),
            )
            .into_any_element(),
    )
}

impl Render for GamesPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let language_now = recorder::i18n::lang();
        if language_now != self.shown_lang {
            self.shown_lang = language_now;
            let placeholder = tr("Search games").into_owned();
            self.search.update(cx, |input, cx| input.set_placeholder(placeholder, window, cx));
        }
        let t = theme::current(cx);
        let wide = f32::from(window.viewport_size().width) >= WIDE;
        let state = self.state.clone();
        let page = div().size_full().flex().flex_col().gap(px(10.));
        let s = state.read(cx);
        let why = s.reasons.get(Capability::GameLibrary);
        if !why.is_empty() {
            let why = why.to_owned();
            return page.child(div().debug_selector(|| "games-unsupported".into()).text_size(px(14.)).child(why));
        }
        let g = s.games.core.as_ref();
        let (count, total) = g.map_or((0, 0), |g| (g.shown.len(), g.total));
        let rows = g.map_or(0, |g| g.rows.len());
        let loading = g.is_some_and(|g| g.loading);
        let status: String = g.map_or_else(String::new, |g| g.status.clone());
        let status = if loading && status.is_empty() { tr("Looking for games…").into_owned() } else { status };
        let (db_mode, syncing) = g.map_or((0, false), |g| (g.db_mode, g.sync_running));
        let show_hidden = g.is_some_and(|g| g.show_hidden);
        let hint = g.and_then(|g| g.hint.clone());
        let hero = hero(&state, s, wide, &t);
        let games = |f: fn(&mut recorder::app::games::Controller<Art>, &mut recorder::app::games::Env)| {
            let state = state.clone();
            act(move |_, cx| {
                state.update(cx, |s, cx| {
                    s.games(cx, f);
                    cx.notify();
                })
            })
        };
        let hidden_state = state.clone();
        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(12.))
            .child(div().text_size(px(20.)).font_weight(FontWeight::SEMIBOLD).child(tr("Games").into_owned()))
            .child(
                div()
                    .flex_1()
                    .min_w(px(120.))
                    .debug_selector(|| "games-search".into())
                    .on_key_down(cx.listener(|p, e: &KeyDownEvent, window, cx| {
                        if e.keystroke.key == "escape" {
                            p.key("escape", window, cx);
                        }
                    }))
                    .child(Input::new(&self.search)),
            );
        let tools = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(12.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(div().debug_selector(|| "games-hidden".into()).child(toggle("games-hidden", show_hidden, false, move |on, _, cx| {
                        let on = *on;
                        hidden_state.update(cx, |s, cx| {
                            s.games(cx, |g, env| g.set_show_hidden(env, on));
                            cx.notify();
                        })
                    })))
                    .child(div().text_size(px(13.)).child(tr("Show hidden").into_owned())),
            )
            .child(button("games-rescan", tr("Scan again").into_owned(), Look::Outline, !loading, None, &t, games(|g, _| g.rescan())))
            .when(db_mode == 1, |d| d.child(button("games-art", tr("Update art").into_owned(), Look::Outline, !syncing, None, &t, games(|g, env| g.db_update(env)))))
            .when(db_mode == 2, |d| {
                d.child(div().text_size(px(13.)).text_color(t.muted_foreground).child(tr("Online art: off").into_owned()))
                    .child(button("games-change", tr("Change").into_owned(), Look::Outline, true, None, &t, games(|g, env| g.db_change(env))))
            })
            .child(div().flex_1().min_w_0().text_right().text_ellipsis().overflow_hidden().whitespace_nowrap().text_size(px(13.)).text_color(t.muted_foreground).child(status));
        let hint = hint.map(|text| {
            div()
                .debug_selector(|| "games-hint".into())
                .flex()
                .flex_none()
                .items_center()
                .gap(px(8.))
                .p(px(8.))
                .bg(t.card)
                .rounded(theme::RADIUS_MD)
                .child(div().flex_1().min_w_0().text_size(px(13.)).child(text))
                .child(button("hint-dismiss", tr("Dismiss").into_owned(), Look::Outline, true, None, &t, games(|g, env| g.hint_dismiss(env))))
                .child(button("hint-update", tr("Update game database").into_owned(), Look::Primary, true, None, &t, games(|g, env| g.hint_update(env))))
        });
        let message = |text: String| div().text_center().text_size(px(14.)).text_color(t.muted_foreground).child(text);
        let (page_entity, grid, focus_handle) = (cx.entity(), state.clone(), self.grid.clone());
        let ring = t.ring;
        let measure = {
            let me = cx.entity();
            canvas(
                move |bounds, _, cx| me.update(cx, |p, cx| p.measured(bounds.size.width.into(), bounds.size.height.into(), wide, cx)),
                |_, _, _, _| {},
            )
            .absolute()
            .size_full()
        };
        let list = uniform_list("games-rows", rows, move |range, _, cx| {
            let t = theme::current(cx);
            let s = grid.read(cx);
            let Some(g) = s.games.core.as_ref() else { return Vec::new() };
            let (_, tile_h) = tile_size(wide);
            range
                .filter_map(|r| g.rows.get(r))
                .map(|row| {
                    div()
                        .flex()
                        .gap(px(GAP))
                        .px(px(INSET))
                        .h(px(tile_h + GAP))
                        .pt(px(INSET))
                        .children(row.iter().map(|x| tile(x, wide, x.idx == g.focus, &grid, &focus_handle, &t)))
                })
                .collect::<Vec<_>>()
        })
        .track_scroll(&self.scroll)
        .size_full();
        let area = div()
            .id("games-grid")
            .debug_selector(|| "games-grid".into())
            .track_focus(&self.grid)
            .on_key_down(move |e: &KeyDownEvent, window, cx| {
                if page_entity.update(cx, |p, cx| p.key(&e.keystroke.key, window, cx)) {
                    cx.stop_propagation();
                }
            })
            .relative()
            .flex_1()
            .min_h(px(60.))
            .border_1()
            .border_color(gpui::transparent_black())
            .focus_visible(move |d| d.border_color(ring))
            .child(measure)
            .when(count > 0, |d| d.child(list))
            .when(total == 0, |d| {
                d.flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(12.))
                    .child(message(if loading { tr("Looking for games…").into_owned() } else { tr("No Steam or Epic games found on this computer.").into_owned() }))
                    .child(button("games-scan-again", tr("Scan again").into_owned(), Look::Outline, !loading, None, &t, games(|g, _| g.rescan())))
            })
            .when(total > 0 && count == 0, |d| d.flex().items_center().justify_center().child(message(tr("No games match.").into_owned())));
        page.child(header)
            .child(tools)
            .children(hint)
            .children(hero)
            .when(wide && count > 0, |d| d.child(div().flex_none().text_size(px(14.)).font_weight(FontWeight::MEDIUM).child(trf("All games ({0})", &[&count]))))
            .child(area)
    }
}

/// The first-visit question; "Not now" has the focus, and keys do nothing until it armed.
pub fn overlay(
    state: &Entity<AppState>,
    not_now: &FocusHandle,
    dialog: &FocusHandle,
    window: &mut Window,
    cx: &mut App,
    t: &Tokens,
) -> Option<AnyElement> {
    let g = state.read(cx).games.core.as_ref()?;
    let (title, detail) = g.sync_dialog.clone()?;
    let armed = g.sync_armed;
    modal::keep_focus(dialog, not_now, window, cx);
    type Answer = fn(&mut recorder::app::games::Controller<Art>, &mut recorder::app::games::Env);
    let run = |f: Answer| {
        let state = state.clone();
        move |cx: &mut App| {
            state.update(cx, |s, cx| {
                s.games(cx, f);
                cx.notify();
            })
        }
    };
    let choice = |id: &'static str, label: String, look: Look, enabled: bool, f: Answer| {
        let go = run(f);
        face(id, label, look, enabled, t).when(enabled, |d| {
            d.tab_index(0).on_click(move |e: &ClickEvent, _, cx| {
                if armed || !matches!(e, ClickEvent::Keyboard(_)) {
                    go(cx)
                }
            })
        })
    };
    let later: Answer = |g, env| g.sync_later(env);
    let close = run(later);
    let card = div()
        .flex()
        .flex_col()
        .gap(px(12.))
        .child(modal::title(title))
        .child(modal::text(detail, t))
        .child(
            modal::buttons()
                .child(choice("sync-never", tr("Don't ask again").into_owned(), Look::Outline, armed, |g, env| g.sync_never(env)))
                .child(
                    face("sync-later", tr("Not now").into_owned(), Look::Outline, true, t)
                        .track_focus(&not_now.clone().tab_stop(true))
                        .on_click({
                            let go = run(later);
                            move |e: &ClickEvent, _, cx| {
                                if armed || !matches!(e, ClickEvent::Keyboard(_)) {
                                    go(cx)
                                }
                            }
                        }),
                )
                .child(choice("sync-now", tr("Sync now").into_owned(), Look::Primary, armed, |g, env| g.sync_now(env))),
        );
    Some(modal::modal("sync-dialog", dialog, card, act(move |_, cx| close(cx)), t))
}
