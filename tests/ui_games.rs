//! Offscreen tests of the Games page (poster grid, hero, keyboard, virtualisation) in the real `ui/app.slint`.
//! The page is fed fake libraries and solid-colour posters; nothing is scanned, decoded or launched here.
mod common;
use common::ui::{advance, capture, click, install_platform, key, window, Shot};
use slint::platform::Key;
use slint::{Image, Model, ModelNotify, ModelRc, ModelTracker, Rgba8Pixel, SharedPixelBuffer, VecModel};
use std::cell::RefCell;
use std::rc::Rc;

slint::slint! {
    import { Palette } from "std-widgets.slint";
    import { App, Pt, GameRow, GameTile } from "../ui/app.slint";
    export { App, Pt, Palette, GameRow, GameTile }
}

struct Fixture {
    ui: App,
    size: (u32, u32),
    win: Rc<slint::platform::software_renderer::MinimalSoftwareWindow>,
    focus_log: Rc<RefCell<Vec<i32>>>,
    play_log: Rc<RefCell<Vec<String>>>,
}

fn solid(r: u8, g: u8, b: u8) -> Image {
    let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(240, 360);
    for p in buf.make_mut_slice() {
        *p = Rgba8Pixel { r, g, b, a: 255 };
    }
    Image::from_rgba8(buf)
}

fn tile(i: usize) -> GameTile {
    let title = format!("Game {i}");
    GameTile { idx: i as i32, key: format!("steam:{}", 100 + i).into(), letter: "G".into(), title: title.into(), source: "Steam".into(), tint: (i % 6) as i32, ..Default::default() }
}

/// `n` games chunked into rows of `cols` (as `src/ui/games.rs` does); every third has a poster.
fn rows(n: usize, cols: usize) -> Vec<GameRow> {
    let tiles: Vec<GameTile> = (0..n)
        .map(|i| {
            let mut t = tile(i);
            if i % 3 == 0 {
                t.poster = solid((i * 37 % 255) as u8, 90, 160);
                t.has_poster = true;
            }
            t
        })
        .collect();
    tiles.chunks(cols).map(|c| GameRow { tiles: ModelRc::new(VecModel::from(c.to_vec())) }).collect()
}

/// A model that records which rows the ListView asks for.
struct Counting {
    rows: Vec<GameRow>,
    asked: Rc<RefCell<Vec<usize>>>,
    notify: ModelNotify,
}
impl Model for Counting {
    type Data = GameRow;
    fn row_count(&self) -> usize {
        self.rows.len()
    }
    fn row_data(&self, i: usize) -> Option<GameRow> {
        self.asked.borrow_mut().push(i);
        self.rows.get(i).cloned()
    }
    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }
}

impl Fixture {
    fn sized(light: bool, w: u32, h: u32) -> Fixture {
        install_platform();
        let ui = App::new().expect("app");
        ui.show().expect("show");
        let win = window(w, h);
        ui.global::<Palette>().set_color_scheme(if light { slint::language::ColorScheme::Light } else { slint::language::ColorScheme::Dark });
        ui.set_page(8);
        let focus_log = Rc::new(RefCell::new(Vec::new()));
        let play_log = Rc::new(RefCell::new(Vec::new()));
        let l = focus_log.clone();
        ui.on_games_focus_changed(move |i| l.borrow_mut().push(i));
        let l = play_log.clone();
        ui.on_games_play(move |k| l.borrow_mut().push(k.to_string()));
        Fixture { ui, size: (w, h), win, focus_log, play_log }
    }
    fn shot(&self) -> Shot {
        capture(self.ui.window(), &self.win, self.size.0, self.size.1)
    }
    /// Pushes `n` games with the grid's current column count (what Rust does after it reads `games-cols`), and the
    /// first one as hero.
    fn load(&self, n: usize) {
        self.shot();
        let cols = self.ui.get_games_cols() as usize;
        self.ui.set_games_rows(ModelRc::new(VecModel::from(rows(n, cols))));
        self.ui.set_games_count(n as i32);
        self.ui.set_games_total(n as i32);
        if n > 0 {
            self.hero(0);
        }
        self.shot();
    }
    fn hero(&self, i: usize) {
        let mut t = tile(i);
        if i % 3 == 0 {
            t.poster = solid(10, 90, 160);
            t.has_poster = true;
        }
        self.ui.set_games_hero(t);
        self.ui.set_games_focus(i as i32);
    }
    fn press(&self, k: Key) {
        key(&self.win, k);
        self.shot();
    }
    fn click_at(&self, p: Pt) {
        self.shot();
        click(&self.win, p.x, p.y);
        self.shot();
    }
}

fn save(f: &Fixture, name: &str) -> Shot {
    let s = f.shot();
    s.save_png(name);
    s
}

fn differs(a: &Shot, b: &Shot, x0: u32, y0: u32, x1: u32, y1: u32) -> bool {
    (y0..y1).any(|y| (x0..x1).any(|x| a.pixel(x, y) != b.pixel(x, y)))
}

#[test]
fn games_page_renders_light_dark_1280x720_and_640x480() {
    for (w, h) in [(1280u32, 720u32), (640, 480)] {
        for light in [true, false] {
            let scheme = if light { "light" } else { "dark" };
            for n in [7usize, 600] {
                let f = Fixture::sized(light, w, h);
                let empty = save(&f, &format!("games-empty-{scheme}-{w}x{h}"));
                f.load(n);
                let s = save(&f, &format!("games-{n}-{scheme}-{w}x{h}"));
                assert!(s.mean_luma() > 1.0 || !light, "not blank");
                // the hero title and the grid are drawn: the page differs from the empty state
                let (gt, gb) = (f.ui.get_games_grid_top() as u32, f.ui.get_games_grid_bottom() as u32);
                let (gl, gr) = (f.ui.get_games_grid_left() as u32, f.ui.get_games_grid_right() as u32);
                assert!(differs(&s, &empty, gl, gt + 2, gr, gb - 2), "grid not drawn {w}x{h} {scheme}");
                let hb = f.ui.get_games_hero_bottom() as u32;
                assert!(hb > 0 && hb < gt, "hero ({hb}) sits above the grid ({gt})");
                assert!(differs(&s, &empty, gl + 10, hb.saturating_sub(100), gl + 300, hb - 5), "hero title not drawn");
            }
        }
    }
}

#[test]
fn games_empty_state_shows_scan_again() {
    for (w, h) in [(1280u32, 720u32), (640, 480)] {
        let f = Fixture::sized(true, w, h);
        let clicks = Rc::new(RefCell::new(0));
        let c = clicks.clone();
        f.ui.on_games_rescan(move || *c.borrow_mut() += 1);
        f.ui.set_games_loading(true);
        let loading = f.shot();
        f.ui.set_games_loading(false);
        let empty = f.shot();
        let at = f.ui.get_games_scan_again_at();
        let (t, b) = (f.ui.get_games_grid_top(), f.ui.get_games_grid_bottom());
        assert!(at.y > t && at.y < b && at.x > f.ui.get_games_grid_left() && at.x < f.ui.get_games_grid_right(), "button inside the page at {w}x{h}");
        assert!(differs(&loading, &empty, 0, t as u32, w, b as u32), "text differs between loading and empty");
        f.click_at(at.clone());
        assert_eq!(*clicks.borrow(), 1);
        // with games the empty state is gone and the button cannot be hit
        f.load(3);
        click(&f.win, at.x, at.y);
        assert_eq!(*clicks.borrow(), 1);
        // a filter with no match says so instead
        f.ui.set_games_count(0);
        f.ui.set_games_rows(ModelRc::new(VecModel::from(Vec::<GameRow>::new())));
        f.shot();
        click(&f.win, at.x, at.y);
        assert_eq!(*clicks.borrow(), 1, "no Scan again when there are games, only no match");
    }
}

#[test]
fn all_games_grid_instantiates_only_visible_rows() {
    let f = Fixture::sized(false, 1280, 720);
    f.shot();
    let cols = f.ui.get_games_cols() as usize;
    let data = rows(5000, cols);
    let asked = Rc::new(RefCell::new(Vec::new()));
    f.ui.set_games_rows(ModelRc::new(Counting { rows: data, asked: asked.clone(), notify: Default::default() }));
    f.ui.set_games_count(5000);
    f.ui.set_games_total(5000);
    f.hero(0);
    f.shot();
    f.shot();
    let (gt, gb) = (f.ui.get_games_grid_top(), f.ui.get_games_grid_bottom());
    let visible_rows = ((gb - gt) / f.ui.get_games_row_height()).ceil() as usize;
    let distinct = |v: &[usize]| v.iter().collect::<std::collections::BTreeSet<_>>().len();
    let first = asked.borrow().clone();
    assert!(!first.is_empty());
    assert!(distinct(&first) <= visible_rows + 2, "asked for {} rows, {visible_rows} fit (5000 games, {cols} columns)", distinct(&first));
    // scroll to the end: far rows come, the first rows are not asked for again
    asked.borrow_mut().clear();
    f.ui.invoke_games_focus_search();
    f.shot();
    for _ in 0..5 {
        f.press(Key::Tab);
    }
    assert!(f.ui.get_games_grid_focused());
    f.press(Key::End);
    for _ in 0..6 {
        advance(100);
        f.shot();
    }
    let later = asked.borrow().clone();
    assert!(later.iter().any(|&r| r > 400), "scrolled to the end: {:?}", later.iter().max());
    assert!(distinct(&later) <= 3 * (visible_rows + 2), "after scrolling {} rows were asked for", distinct(&later));
    assert!(!later.iter().any(|&r| r < 100), "the first rows are not requested again at the end");
}

#[test]
fn cols_follow_width() {
    let cols = |w: u32, h: u32| {
        let f = Fixture::sized(true, w, h);
        f.shot();
        f.ui.get_games_cols()
    };
    let (c640, c1000, c1280) = (cols(640, 480), cols(1000, 480), cols(1280, 720));
    assert!(c1280 >= 8, "1280 wide: {c1280}");
    assert!(c640 >= 4, "640 wide: {c640}");
    assert!(c640 < c1000 && c1280 >= c1000, "{c640} {c1000} {c1280}: a wider window never has fewer columns (the tiles grow past 900 px)");
}

#[test]
fn arrow_keys_move_focus_and_reveal_row() {
    let f = Fixture::sized(false, 1280, 720);
    f.load(300);
    let cols = f.ui.get_games_cols();
    // Tab into the grid: search, show hidden, rescan, Play, (Record is disabled), Hide, grid
    f.ui.invoke_games_focus_search();
    f.shot();
    for _ in 0..5 {
        f.press(Key::Tab);
    }
    assert!(f.ui.get_games_grid_focused(), "grid reached with Tab");
    f.shot().save_png("games-focus-ring-dark");
    f.focus_log.borrow_mut().clear();
    for _ in 0..10 {
        f.press(Key::DownArrow);
    }
    advance(400);
    f.shot();
    assert_eq!(f.ui.get_games_focus(), 10 * cols);
    assert_eq!(f.focus_log.borrow().len(), 10, "one announcement per move");
    let p = f.ui.invoke_games_tile_at(10 * cols);
    let (t, b) = (f.ui.get_games_grid_top(), f.ui.get_games_grid_bottom());
    assert!(p.y > t && p.y < b, "focused tile at {} outside the grid {t}..{b}", p.y);
    assert!(f.ui.get_games_scroll() > 0.0);
    // back to the top
    f.press(Key::Home);
    advance(400);
    f.shot();
    assert_eq!(f.ui.get_games_focus(), 0);
    assert!(f.ui.get_games_scroll() < 1.0);
    // Right / Left step by one and stop at the ends
    f.press(Key::LeftArrow);
    assert_eq!(f.ui.get_games_focus(), 0);
    f.press(Key::RightArrow);
    assert_eq!(f.ui.get_games_focus(), 1);
    f.press(Key::End);
    assert_eq!(f.ui.get_games_focus(), 299);
    f.press(Key::RightArrow);
    assert_eq!(f.ui.get_games_focus(), 299);
    advance(400);
    f.shot();
    let p = f.ui.invoke_games_tile_at(299);
    assert!(p.y > t && p.y < b, "last tile visible at {}", p.y);
}

#[test]
fn tab_walk_enters_grid_once_and_leaves() {
    let f = Fixture::sized(true, 1280, 720);
    f.load(40);
    f.ui.invoke_games_focus_search();
    f.shot();
    assert!(f.ui.get_games_search_focused());
    let hero_buttons = [f.ui.get_games_hero_play_at(), f.ui.get_games_hero_hide_at()];
    // each Tab: where is the focus? search -> show hidden -> rescan -> Play -> Hide -> grid
    let mut grid_steps = Vec::new();
    for step in 1..=7 {
        f.press(Key::Tab);
        grid_steps.push((step, f.ui.get_games_grid_focused(), f.ui.get_games_search_focused()));
    }
    // the grid is entered exactly once in the first walk and the focus leaves it on the next Tab
    let in_grid: Vec<i32> = grid_steps.iter().filter(|s| s.1).map(|s| s.0).collect();
    assert_eq!(in_grid, [5], "{grid_steps:?}: Tab reaches the grid on the 5th stop (disabled Record skipped) and leaves it");
    assert!(hero_buttons[0].x > 0.0);
    // Shift+Tab returns to the grid from whatever follows, then walks back to the search with no trap
    key(&f.win, "\t");
    let shift_tab = |f: &Fixture| {
        use slint::platform::WindowEvent;
        f.win.dispatch_event(WindowEvent::KeyPressed { text: Key::Shift.into() });
        f.win.dispatch_event(WindowEvent::KeyPressed { text: Key::Backtab.into() });
        f.win.dispatch_event(WindowEvent::KeyReleased { text: Key::Backtab.into() });
        f.win.dispatch_event(WindowEvent::KeyReleased { text: Key::Shift.into() });
        f.shot();
    };
    f.ui.invoke_games_focus_search();
    f.shot();
    for _ in 0..5 {
        f.press(Key::Tab);
    }
    assert!(f.ui.get_games_grid_focused());
    shift_tab(&f);
    assert!(!f.ui.get_games_grid_focused(), "Shift+Tab leaves the grid backwards");
    for _ in 0..4 {
        shift_tab(&f);
    }
    assert!(f.ui.get_games_search_focused(), "Shift+Tab walks back to the search");
}

#[test]
fn enter_on_tile_emits_play_with_key() {
    let f = Fixture::sized(true, 1280, 720);
    f.load(30);
    f.ui.invoke_games_focus_search();
    f.shot();
    for _ in 0..5 {
        f.press(Key::Tab);
    }
    assert!(f.ui.get_games_grid_focused());
    f.press(Key::RightArrow);
    f.press(Key::RightArrow);
    f.press(Key::Return);
    assert_eq!(*f.play_log.borrow(), ["steam:102"]);
    // busy (a recording is starting or stopping): Enter does nothing
    f.ui.set_busy(true);
    f.shot();
    f.press(Key::Return);
    assert_eq!(f.play_log.borrow().len(), 1);
    f.ui.set_busy(true);
    f.click_at(f.ui.get_games_hero_play_at());
    assert_eq!(f.play_log.borrow().len(), 1, "the hero's Play is off while busy too");
    f.ui.set_busy(false);
    f.shot();
    // the hero's Play plays the hero's game
    f.hero(4);
    f.click_at(f.ui.get_games_hero_play_at());
    assert_eq!(f.play_log.borrow().last().map(String::as_str), Some("steam:104"));
    // Hide asks Rust to hide that key
    let hidden = Rc::new(RefCell::new(Vec::new()));
    let h = hidden.clone();
    f.ui.on_games_hide(move |k, hide| h.borrow_mut().push((k.to_string(), hide)));
    f.click_at(f.ui.get_games_hero_hide_at());
    assert_eq!(*hidden.borrow(), [("steam:104".to_string(), true)]);
}

#[test]
fn pointer_click_selects_without_scrolling() {
    let f = Fixture::sized(true, 1280, 720);
    f.load(300);
    f.shot();
    f.ui.set_games_focus(-1);
    // a tile that is only partly visible at the bottom edge
    let cols = f.ui.get_games_cols();
    let last_row = ((f.ui.get_games_grid_bottom() - f.ui.get_games_grid_top()) / f.ui.get_games_row_height()).floor() as i32;
    let i = last_row * cols;
    let p = f.ui.invoke_games_tile_at(i);
    let before = f.ui.get_games_scroll();
    f.focus_log.borrow_mut().clear();
    // the row is only partly visible: click the part that is
    let p = Pt { x: p.x, y: p.y.min(f.ui.get_games_grid_bottom() - 4.0) };
    f.click_at(p);
    advance(400);
    f.shot();
    assert_eq!(f.ui.get_games_focus(), i);
    assert_eq!(f.ui.get_games_scroll(), before, "a click never scrolls");
    assert_eq!(*f.focus_log.borrow(), [i]);
    assert!(f.ui.get_games_grid_focused(), "the grid has the keyboard after a click");
}

#[test]
fn tiles_have_accessible_labels() {
    let f = Fixture::sized(true, 1280, 720);
    let mut r = rows(4, 4);
    let mut t = tile(1);
    t.live = true;
    t.recording = true;
    t.hidden = true;
    r[0].tiles = ModelRc::new(VecModel::from(vec![tile(0), t, tile(2), tile(3)]));
    f.shot();
    f.ui.set_games_rows(ModelRc::new(VecModel::from(r)));
    f.ui.set_games_count(4);
    f.ui.set_games_total(4);
    f.shot();
    assert_eq!(f.ui.invoke_games_tile_label(0).as_str(), "Game 0, Steam");
    assert_eq!(f.ui.invoke_games_tile_label(1).as_str(), "Game 1, Steam, running, recording, hidden");
    // the label is what the tile exposes: the source says so
    let src = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/ui/components/poster-tile.slint")).unwrap();
    assert!(src.contains("accessible-role: button;") && src.contains("accessible-label: TileLabel.of(root.tile);"));
}

#[test]
fn hero_buttons_and_search_hooks_inside_window_at_640x480() {
    for (w, h) in [(640u32, 480u32), (1280, 720)] {
        let f = Fixture::sized(false, w, h);
        f.load(20);
        for (name, p) in [("search", f.ui.get_games_search_at()), ("show hidden", f.ui.get_games_show_hidden_at()), ("rescan", f.ui.get_games_rescan_at()), ("play", f.ui.get_games_hero_play_at()), ("record", f.ui.get_games_hero_record_at()), ("hide", f.ui.get_games_hero_hide_at())] {
            assert!(p.x > 0.0 && p.x < w as f32 && p.y > 0.0 && p.y < h as f32, "{name} at ({}, {}) outside {w}x{h}", p.x, p.y);
        }
        let (play, rec, hide) = (f.ui.get_games_hero_play_at(), f.ui.get_games_hero_record_at(), f.ui.get_games_hero_hide_at());
        assert!(play.x < rec.x && rec.x < hide.x, "buttons in order, not overlapping");
        // the buttons sit above the grid and the grid still has room for a row
        assert!(hide.y < f.ui.get_games_grid_top());
        assert!(f.ui.get_games_grid_bottom() - f.ui.get_games_grid_top() >= f.ui.get_games_row_height() * 0.8, "grid height at {w}x{h}");
        let s = f.shot();
        s.save_png(&format!("games-hooks-{w}x{h}"));
    }
}

#[test]
fn tile_states_render_in_both_schemes() {
    for light in [true, false] {
        let f = Fixture::sized(light, 1280, 720);
        f.shot();
        let mut v: Vec<GameTile> = (0..8).map(tile).collect();
        v[1].icon = solid(240, 240, 240);
        v[2].live = true;
        v[3].live = true;
        v[3].recording = true;
        v[4].hidden = true;
        v[5].hidden = true;
        v[5].poster = solid(30, 120, 80);
        v[5].has_poster = true;
        v[6].title = "A very long game title that has to wrap and be cut at the end of the poster".into();
        v[7].live = true;
        v[7].title = "Ünïcode Gämé: Ωmega".into();
        let cols = f.ui.get_games_cols() as usize;
        let rows: Vec<GameRow> = v.chunks(cols).map(|c| GameRow { tiles: ModelRc::new(VecModel::from(c.to_vec())) }).collect();
        f.ui.set_games_rows(ModelRc::new(VecModel::from(rows)));
        f.ui.set_games_count(8);
        f.ui.set_games_total(8);
        let mut hero = v[3].clone();
        hero.hidden = true;
        f.ui.set_games_hero(hero);
        f.ui.set_games_focus(3);
        let s = f.shot();
        s.save_png(&format!("games-states-{}", if light { "light" } else { "dark" }));
        assert_eq!(f.ui.invoke_games_tile_label(3).as_str(), "Game 3, Steam, running, recording");
        assert_eq!(f.ui.invoke_games_tile_label(4).as_str(), "Game 4, Steam, hidden");
    }
}

#[test]
fn slash_focuses_search_escape_clears_it_and_page_keys_jump_rows() {
    let f = Fixture::sized(false, 1280, 720);
    f.load(300);
    let searched = Rc::new(RefCell::new(Vec::new()));
    let l = searched.clone();
    f.ui.on_games_search_changed(move |q| l.borrow_mut().push(q.to_string()));
    f.ui.invoke_games_focus_search();
    f.shot();
    for _ in 0..5 {
        f.press(Key::Tab);
    }
    assert!(f.ui.get_games_grid_focused());
    let cols = f.ui.get_games_cols();
    // PageDown skips a screenful minus one row, PageUp comes back
    f.press(Key::PageDown);
    let first_jump = f.ui.get_games_focus();
    assert!(first_jump >= cols && first_jump % cols == 0, "PageDown from 0 lands on a row start: {first_jump}");
    f.press(Key::PageUp);
    assert_eq!(f.ui.get_games_focus(), 0);
    // `/` goes to the search box and typing is text there
    key(&f.win, "/");
    f.shot();
    assert!(f.ui.get_games_search_focused());
    key(&f.win, "a");
    f.shot();
    // Escape in the grid clears a non-empty search (the text the box holds is two-way bound)
    f.ui.set_games_query("abc".into());
    f.ui.invoke_games_focus_search();
    f.shot();
    for _ in 0..5 {
        f.press(Key::Tab);
    }
    assert!(f.ui.get_games_grid_focused());
    searched.borrow_mut().clear();
    f.press(Key::Escape);
    assert_eq!(*searched.borrow(), [""], "Esc clears the search and announces it");
    assert_eq!(f.ui.get_games_query().as_str(), "");
    f.press(Key::Escape);
    assert_eq!(searched.borrow().len(), 1, "with nothing to clear Esc is left alone");
}

#[test]
fn the_current_tile_is_marked_and_a_resize_reports_the_viewport() {
    let f = Fixture::sized(false, 1280, 720);
    f.load(40);
    let reports = Rc::new(RefCell::new(0));
    let r = reports.clone();
    f.ui.on_games_viewport(move |_, _| *r.borrow_mut() += 1);
    f.ui.set_games_focus(0);
    let with_mark = f.shot();
    f.ui.set_games_focus(-1);
    let without = f.shot();
    let p = f.ui.invoke_games_tile_at(0);
    // the outline sits on the tile's border: left edge column, a few pixels out
    let (x, y) = (p.x as u32 - 60, p.y as u32);
    assert!(differs(&with_mark, &without, x - 6, y - 20, x + 6, y + 20), "the current tile is outlined");
    *reports.borrow_mut() = 0;
    f.ui.set_games_focus(0);
    // the page reports its rows when the grid's column count changes
    f.win.set_size(slint::PhysicalSize::new(640, 720));
    capture(f.ui.window(), &f.win, 640, 720);
    assert!(*reports.borrow() > 0, "a change of the column count reports the viewport");
}

#[test]
fn the_page_reports_visible_rows_when_it_scrolls_and_when_it_grows() {
    let f = Fixture::sized(false, 1280, 720);
    f.load(300);
    let seen = Rc::new(RefCell::new(Vec::<(i32, i32)>::new()));
    let l = seen.clone();
    f.ui.on_games_viewport(move |a, b| l.borrow_mut().push((a, b)));
    f.ui.invoke_games_focus_search();
    f.shot();
    for _ in 0..5 {
        f.press(Key::Tab);
    }
    for _ in 0..10 {
        f.press(Key::DownArrow);
    }
    for _ in 0..6 {
        advance(100);
        f.shot();
    }
    let (first, last) = *seen.borrow().last().expect("scrolling reports the rows");
    assert!(first >= 5 && last >= 10 && last >= first, "rows {first}..{last} after scrolling to row 10");
    // a taller window shows more rows: reported without any scroll
    seen.borrow_mut().clear();
    f.win.set_size(slint::PhysicalSize::new(1280, 1000));
    capture(f.ui.window(), &f.win, 1280, 1000);
    let (a, b) = *seen.borrow().last().expect("a taller grid reports");
    assert!(b - a >= 2, "{a}..{b}");
}

/// Eight tiles, the hero is game `hero_i`; `live` marks tiles 2 and 3 and the hero.
fn with_live(f: &Fixture, live: bool) {
    let cols = f.ui.get_games_cols() as usize;
    let tiles: Vec<GameTile> = (0..8)
        .map(|i| {
            let mut t = tile(i);
            t.live = live && (i == 2 || i == 3);
            t.recording = live && i == 3;
            t
        })
        .collect();
    let rows: Vec<GameRow> = tiles.chunks(cols).map(|c| GameRow { tiles: ModelRc::new(VecModel::from(c.to_vec())) }).collect();
    f.ui.set_games_rows(ModelRc::new(VecModel::from(rows)));
    f.ui.set_games_count(8);
    f.ui.set_games_total(8);
    let mut hero = tile(2);
    hero.live = live;
    f.ui.set_games_hero(hero);
    f.ui.set_games_focus(2);
}

#[test]
fn live_badge_renders_on_tile_and_hero() {
    for (w, h) in [(1280u32, 720u32), (640, 480)] {
        for light in [true, false] {
            let scheme = if light { "light" } else { "dark" };
            let f = Fixture::sized(light, w, h);
            f.shot();
            with_live(&f, false);
            let idle = f.shot();
            with_live(&f, true);
            let live = save(&f, &format!("games-live-{scheme}-{w}x{h}"));
            let (gt, gb, gl, gr) = (f.ui.get_games_grid_top() as u32, f.ui.get_games_grid_bottom() as u32, f.ui.get_games_grid_left() as u32, f.ui.get_games_grid_right() as u32);
            assert!(differs(&live, &idle, gl, gt, gr, gb), "LIVE/REC badges not drawn on the tiles {w}x{h} {scheme}");
            let hb = f.ui.get_games_hero_bottom() as u32;
            assert!(differs(&live, &idle, gl, 0, gr, hb.min(gt)), "LIVE badge not drawn on the hero {w}x{h} {scheme}");
            assert_eq!(f.ui.invoke_games_tile_label(2).as_str(), "Game 2, Steam, running");
        }
    }
}

#[test]
fn play_disabled_when_live_and_record_only_then() {
    let f = Fixture::sized(false, 1280, 720);
    let rec_log = Rc::new(RefCell::new(Vec::new()));
    let l = rec_log.clone();
    f.ui.on_games_record(move |k| l.borrow_mut().push(k.to_string()));
    f.shot();
    with_live(&f, false);
    f.shot();
    f.click_at(f.ui.get_games_hero_play_at());
    assert_eq!(*f.play_log.borrow(), ["steam:102"], "idle game: Play works");
    f.play_log.borrow_mut().clear();
    // Record is not offered (and not clickable) while the game is not running
    f.click_at(f.ui.get_games_hero_record_at());
    assert!(rec_log.borrow().is_empty());
    with_live(&f, true);
    f.shot();
    f.click_at(f.ui.get_games_hero_play_at());
    assert!(f.play_log.borrow().is_empty(), "running game: Play is disabled");
    f.click_at(f.ui.get_games_hero_record_at());
    assert_eq!(*rec_log.borrow(), ["steam:102"], "running game: Record is enabled");
}

#[test]
fn no_active_animations_after_leaving_games_page() {
    let f = Fixture::sized(false, 1280, 720);
    f.load(12);
    with_live(&f, true);
    f.shot();
    f.ui.set_page(0);
    for _ in 0..3 {
        advance(400);
        f.shot();
    }
    assert!(!f.ui.window().has_active_animations(), "nothing keeps animating once the Games page is left");
}

#[test]
fn hero_shows_rec_and_stop_while_the_game_is_recorded() {
    for light in [true, false] {
        let scheme = if light { "light" } else { "dark" };
        let f = Fixture::sized(light, 1280, 720);
        let rec_log = Rc::new(RefCell::new(Vec::new()));
        let l = rec_log.clone();
        f.ui.on_games_record(move |k| l.borrow_mut().push(k.to_string()));
        f.shot();
        with_live(&f, true);
        let live = f.shot();
        let mut hero = f.ui.get_games_hero();
        hero.recording = true;
        f.ui.set_games_hero(hero);
        let rec = save(&f, &format!("games-recording-{scheme}-1280x720"));
        let (gl, gr, gt) = (f.ui.get_games_grid_left() as u32, f.ui.get_games_grid_right() as u32, f.ui.get_games_grid_top() as u32);
        assert!(differs(&rec, &live, gl, 0, gr, (f.ui.get_games_hero_bottom() as u32).min(gt)), "REC badge / Stop label not drawn on the hero {scheme}");
        assert_eq!(f.ui.invoke_games_tile_label(2).as_str(), "Game 2, Steam, running");
        // the same button is Stop and still sends the key
        f.click_at(f.ui.get_games_hero_record_at());
        assert_eq!(*rec_log.borrow(), ["steam:102"], "Stop is clickable");
    }
}

// ---------------------------------------------------------------- game database freshness: dialog and hint

use recorder::games::sync::{dialog_text, hint_text, Hint};

#[derive(Default)]
struct Answers {
    now: usize,
    later: usize,
    never: usize,
}

fn open_dialog(f: &Fixture, armed: bool) -> Rc<RefCell<Answers>> {
    let text = dialog_text(12);
    let (title, detail) = text.split_once('\n').unwrap();
    f.ui.set_game_sync_title(title.into());
    f.ui.set_game_sync_detail(detail.into());
    f.ui.set_game_sync_armed(armed);
    f.ui.set_game_sync_open(true);
    let a = Rc::new(RefCell::new(Answers::default()));
    let l = a.clone();
    f.ui.on_game_sync_now(move || l.borrow_mut().now += 1);
    let l = a.clone();
    f.ui.on_game_sync_later(move || l.borrow_mut().later += 1);
    let l = a.clone();
    f.ui.on_game_sync_never(move || l.borrow_mut().never += 1);
    f.shot();
    a
}

fn counts(a: &Rc<RefCell<Answers>>) -> (usize, usize, usize) {
    let a = a.borrow();
    (a.now, a.later, a.never)
}

#[test]
fn sync_dialog_renders_light_dark_640x480_and_1280x720() {
    for (w, h) in [(640u32, 480u32), (1280, 720)] {
        for light in [true, false] {
            let scheme = if light { "light" } else { "dark" };
            let f = Fixture::sized(light, w, h);
            f.load(7);
            let before = f.shot();
            open_dialog(&f, true);
            let s = save(&f, &format!("sync-dialog-{scheme}-{w}x{h}"));
            assert!(differs(&s, &before, 0, 0, w, h), "dialog not drawn");
            let (l, r, t, b) = (f.ui.get_game_sync_card_left(), f.ui.get_game_sync_card_right(), f.ui.get_game_sync_card_top(), f.ui.get_game_sync_card_bottom());
            assert!(l >= 0.0 && r <= w as f32 && t >= 0.0 && b <= h as f32, "card inside the window {l} {r} {t} {b} at {w}x{h}");
            assert!(f.ui.get_game_sync_detail_bottom() <= b && f.ui.get_game_sync_detail_right() <= r, "all the text is inside the card");
            for p in [f.ui.get_game_sync_later_at(), f.ui.get_game_sync_now_at(), f.ui.get_game_sync_never_at()] {
                assert!(p.x > l && p.x < r && p.y > t && p.y < b, "button inside the card at {w}x{h}");
            }
            assert!(f.ui.get_game_sync_detail_bottom() < f.ui.get_game_sync_later_at().y, "text sits above the buttons");
        }
    }
}

#[test]
fn sync_dialog_default_focus_is_not_now() {
    let f = Fixture::sized(false, 1280, 720);
    let a = open_dialog(&f, true);
    assert_eq!(f.ui.get_game_sync_focused(), 0);
    f.press(Key::Return);
    assert_eq!(counts(&a), (0, 1, 0), "Enter on the default focus is Not now");
}

#[test]
fn enter_on_not_now_does_not_sync_and_tab_walks_the_three_buttons() {
    let f = Fixture::sized(false, 1280, 720);
    let a = open_dialog(&f, true);
    f.press(Key::Tab);
    assert_eq!(f.ui.get_game_sync_focused(), 1);
    f.press(Key::Tab);
    assert_eq!(f.ui.get_game_sync_focused(), 2);
    f.press(Key::Tab);
    assert_eq!(f.ui.get_game_sync_focused(), 0, "wraps; focus never leaves the dialog");
    f.press(Key::LeftArrow);
    assert_eq!(f.ui.get_game_sync_focused(), 2);
    f.press(Key::Return);
    assert_eq!(counts(&a), (0, 0, 1), "Enter presses the focused button");
    f.press(Key::RightArrow);
    f.press(Key::RightArrow);
    assert_eq!(f.ui.get_game_sync_focused(), 1);
    key(&f.win, " ");
    f.shot();
    assert_eq!(counts(&a), (1, 0, 1), "Space presses the focused button too");
}

#[test]
fn esc_and_scrim_click_mean_not_now() {
    let f = Fixture::sized(false, 1280, 720);
    let a = open_dialog(&f, false);
    f.press(Key::Escape);
    assert_eq!(counts(&a), (0, 1, 0), "Esc works even before the dialog is armed");
    f.click_at(Pt { x: 4.0, y: 4.0 });
    assert_eq!(counts(&a), (0, 2, 0), "the dimmed backdrop is Not now");
    let (l, t) = (f.ui.get_game_sync_card_left(), f.ui.get_game_sync_card_top());
    f.click_at(Pt { x: l + 3.0, y: t + 3.0 });
    assert_eq!(counts(&a), (0, 2, 0), "the card absorbs clicks");
}

#[test]
fn enter_within_500ms_does_nothing() {
    let f = Fixture::sized(false, 1280, 720);
    let a = open_dialog(&f, false);
    f.press(Key::Return);
    key(&f.win, " ");
    f.shot();
    f.press(Key::Tab);
    f.press(Key::Return);
    assert_eq!(counts(&a), (0, 0, 0), "keys are dead until Rust arms the dialog");
    assert!(!f.ui.get_game_sync_now_enabled());
    f.click_at(f.ui.get_game_sync_now_at());
    f.click_at(f.ui.get_game_sync_never_at());
    assert_eq!(counts(&a), (0, 0, 0), "the buttons with effects ignore clicks until armed");
    f.click_at(f.ui.get_game_sync_later_at());
    assert_eq!(counts(&a), (0, 1, 0), "Not now always works");
    f.ui.set_game_sync_armed(true);
    f.shot();
    f.click_at(f.ui.get_game_sync_now_at());
    assert_eq!(counts(&a), (1, 1, 0), "armed: Sync now answers a click");
}

#[test]
fn a_closed_dialog_takes_no_keys_and_a_reopened_one_starts_on_not_now() {
    let f = Fixture::sized(false, 1280, 720);
    f.load(5);
    let a = open_dialog(&f, true);
    f.press(Key::Tab);
    assert_eq!(f.ui.get_game_sync_focused(), 1);
    f.ui.set_game_sync_open(false);
    f.shot();
    f.press(Key::Return);
    assert_eq!(counts(&a), (0, 0, 0), "a closed dialog does not answer");
    f.ui.set_game_sync_open(true);
    f.shot();
    assert_eq!(f.ui.get_game_sync_focused(), 0);
}

fn show_hint(f: &Fixture, h: Hint) {
    f.ui.set_game_db_mode(1);
    f.ui.set_game_hint_text(hint_text(&h).into());
    f.ui.set_game_hint_visible(true);
    f.shot();
}

#[test]
fn hint_renders_light_dark_and_never_intersects_play_or_record() {
    for (w, h) in [(640u32, 480u32), (1280, 720)] {
        for light in [true, false] {
            let scheme = if light { "light" } else { "dark" };
            let f = Fixture::sized(light, w, h);
            f.load(8);
            with_live(&f, true);
            let before = f.shot();
            show_hint(&f, Hint::Stale { days: 41 });
            let s = save(&f, &format!("hint-{scheme}-{w}x{h}"));
            let (l, r, t, b) = (f.ui.get_game_hint_left(), f.ui.get_game_hint_right(), f.ui.get_game_hint_top(), f.ui.get_game_hint_bottom());
            assert!(differs(&s, &before, l as u32, t as u32, r as u32, b as u32), "hint not drawn");
            assert!(l >= 0.0 && r <= w as f32 && t >= 0.0 && b <= h as f32, "hint inside the window {l} {r} {t} {b}");
            // the buttons are about 100 x 36 px: no part of Play, Record or Hide may sit under the hint
            for p in [f.ui.get_games_hero_play_at(), f.ui.get_games_hero_record_at(), f.ui.get_games_hero_hide_at()] {
                let hit = p.x + 60.0 > l && p.x - 60.0 < r && p.y + 20.0 > t && p.y - 20.0 < b;
                assert!(!hit, "hint ({l}..{r}, {t}..{b}) covers a hero button at ({}, {}) at {w}x{h}", p.x, p.y);
            }
            // the longer text still fits (two lines of copy and the two buttons)
            show_hint(&f, Hint::MissingArt { n: 120 });
            assert!(f.ui.get_game_hint_bottom() < f.ui.get_games_hero_bottom() + 40.0 || w < 900, "hint is a small card");
        }
    }
}

#[test]
fn hint_buttons_answer_clicks_and_the_card_absorbs_the_rest() {
    let f = Fixture::sized(false, 1280, 720);
    f.load(6);
    let log = Rc::new(RefCell::new(Vec::<&'static str>::new()));
    let l = log.clone();
    f.ui.on_game_hint_update(move || l.borrow_mut().push("update"));
    let l = log.clone();
    f.ui.on_game_hint_dismiss(move || l.borrow_mut().push("dismiss"));
    show_hint(&f, Hint::Stale { days: 31 });
    let (l, r, t, b) = (f.ui.get_game_hint_left(), f.ui.get_game_hint_right(), f.ui.get_game_hint_top(), f.ui.get_game_hint_bottom());
    f.click_at(Pt { x: r - 30.0, y: b - 20.0 });
    f.click_at(Pt { x: r - 265.0, y: b - 20.0 });
    assert_eq!(*log.borrow(), ["update", "dismiss"]);
    // a click on the card's text area does not fall through to the page behind
    f.click_at(Pt { x: l + 20.0, y: t + 12.0 });
    assert_eq!(log.borrow().len(), 2);
    // hidden: no hit
    f.ui.set_game_hint_visible(false);
    f.shot();
    f.click_at(Pt { x: r - 30.0, y: b - 20.0 });
    assert_eq!(log.borrow().len(), 2);
}

#[test]
fn hint_does_not_take_keyboard_focus() {
    let f = Fixture::sized(false, 1280, 720);
    f.load(6);
    f.ui.invoke_games_focus_search();
    f.shot();
    assert!(f.ui.get_games_search_focused());
    show_hint(&f, Hint::Stale { days: 31 });
    assert!(f.ui.get_games_search_focused(), "a hint appearing must not steal the focus");
}

#[test]
fn header_shows_the_art_controls_for_each_choice() {
    for (w, h) in [(640u32, 480u32), (1280, 720)] {
        for mode in [0, 1, 2] {
            let f = Fixture::sized(true, w, h);
            f.load(6);
            f.ui.set_game_db_mode(mode);
            f.ui.set_games_status("Updated art for 4 games · 1 still without art".into());
            let s = save(&f, &format!("games-db-mode{mode}-light-{w}x{h}"));
            assert!(s.mean_luma() > 1.0);
        }
    }
    let f = Fixture::sized(true, 640, 480);
    f.load(6);
    f.ui.set_game_db_mode(2);
    let changed = Rc::new(RefCell::new(0));
    let c = changed.clone();
    f.ui.on_game_db_change(move || *c.borrow_mut() += 1);
    f.shot();
    // "Change" sits at the right end of the left-aligned header controls: walk the header row to find it
    let y = f.ui.get_games_rescan_at().y;
    let hit = (0..640).step_by(8).find(|&x| {
        f.click_at(Pt { x: x as f32, y });
        *changed.borrow() > 0
    });
    assert!(hit.is_some(), "the Change button is clickable at 640x480");
}
