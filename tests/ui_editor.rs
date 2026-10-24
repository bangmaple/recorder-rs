//! Offscreen tests of the Editor page in the real `ui/app.slint` (software renderer, no window, no sound).
//! The Rust glue (`src/ui/editor.rs`) lives in the binary crate, so these tests wire the same callbacks to a real
//! `Session` themselves (`Rig`), using the library helpers the glue uses (`view`, `seek_fraction`, ...).
//! One test (`open_probes_a_generated_clip`, ignored) needs ffmpeg/ffprobe on PATH.
mod common;
use common::ui::{capture, click, hover, install_platform, key, window, Shot};
use recorder::editor::open::{open_session_from_path, Landing, Loader};
use recorder::editor::probe::MediaInfo;
use recorder::editor::session::Session;
use recorder::editor::view::{seek_fraction, step_playhead, trim_to_fraction, view};
use slint::platform::software_renderer::MinimalSoftwareWindow;
use slint::platform::{Key, PointerEventButton, WindowEvent};
use slint::{Model, ModelRc, VecModel};
use std::cell::RefCell;
use std::rc::Rc;

slint::slint! {
    import { Palette } from "std-widgets.slint";
    import { App, Pt, VideoRow, ClipRow, TimelineSeg } from "../ui/app.slint";
    import { NotYetState } from "../ui/components/not-yet.slint";
    export { App, Pt, Palette, NotYetState, VideoRow, ClipRow, TimelineSeg }
}

const W: u32 = 720;
const H: u32 = 520;

struct Fixture {
    ui: App,
    size: (u32, u32),
    win: Rc<MinimalSoftwareWindow>,
}

impl Fixture {
    fn new(light: bool) -> Fixture {
        Fixture::sized(light, W, H)
    }
    fn sized(light: bool, w: u32, h: u32) -> Fixture {
        install_platform();
        let ui = App::new().expect("app");
        ui.show().expect("show");
        let win = window(w, h);
        ui.global::<Palette>().set_color_scheme(if light { slint::language::ColorScheme::Light } else { slint::language::ColorScheme::Dark });
        Fixture { ui, size: (w, h), win }
    }
    fn shot(&self) -> Shot {
        capture(self.ui.window(), &self.win, self.size.0, self.size.1)
    }
    fn click_at(&self, p: Pt) {
        self.shot();
        click(&self.win, p.x, p.y);
        self.shot();
    }
    fn tip(&self) -> (bool, String) {
        let s = self.ui.global::<NotYetState>();
        (s.get_visible(), s.get_text().to_string())
    }
    /// (left, top, width, height) of the timeline track, after a layout pass.
    fn track(&self) -> (f32, f32, f32, f32) {
        self.shot();
        (self.ui.get_ed_track_left(), self.ui.get_ed_track_top(), self.ui.get_ed_track_width(), self.ui.get_ed_track_height())
    }
    /// Window x of the point `frac` along the track and the y of its middle.
    fn at_fraction(&self, frac: f32) -> (f32, f32) {
        let (l, t, w, h) = self.track();
        (l + frac * w, t + h / 2.0)
    }
    fn click_track(&self, frac: f32) {
        let (x, y) = self.at_fraction(frac);
        click(&self.win, x, y);
        self.shot();
    }
    /// Press at `from`, move to each of `to` (fractions of the track), release.
    fn drag_track(&self, from: f32, to: &[f32]) {
        let (x, y) = self.at_fraction(from);
        let pos = |x: f32| slint::LogicalPosition::new(x, y);
        self.win.dispatch_event(WindowEvent::PointerMoved { position: pos(x) });
        self.win.dispatch_event(WindowEvent::PointerPressed { position: pos(x), button: PointerEventButton::Left });
        let mut last = x;
        for f in to {
            last = self.at_fraction(*f).0;
            self.win.dispatch_event(WindowEvent::PointerMoved { position: pos(last) });
        }
        self.win.dispatch_event(WindowEvent::PointerReleased { position: pos(last), button: PointerEventButton::Left });
        self.shot();
    }
}

fn info(dur: f64) -> MediaInfo {
    MediaInfo {
        duration_s: dur,
        width: 1280,
        height: 720,
        fps: 30.0,
        fps_num: 30,
        fps_den: 1,
        pix_fmt: "yuv420p".into(),
        vcodec: "h264".into(),
        acodec: None,
        bit_rate: None,
        size_bytes: 0,
    }
}

/// A fake session, no ffprobe: clips are (path, seconds).
fn session(clips: &[(&str, f64)]) -> Session {
    let mut it = clips.iter();
    let &(p, d) = it.next().expect("one clip");
    let mut s = Session::open(p.into(), info(d)).unwrap_or_else(|e| panic!("{e}"));
    for &(p, d) in it {
        assert_eq!(s.add_clip(p.into(), info(d)), Ok(()));
    }
    s
}

/// What `src/ui/editor.rs` does after every operation.
fn refresh(ui: &App, s: &Session, segs: &VecModel<TimelineSeg>, clips: &VecModel<ClipRow>) {
    let v = view(s);
    ui.set_editor_open(true);
    ui.set_playhead(v.playhead);
    ui.set_playhead_seg(v.playhead_seg.map_or(-1, |i| i as i32));
    ui.set_playhead_text(v.playhead_text.into());
    ui.set_duration_text(v.duration_text.into());
    ui.set_selected_clip(v.selected as i32);
    segs.set_vec(v.segments.iter().map(|&(from, to)| TimelineSeg { from, to }).collect::<Vec<_>>());
    clips.set_vec(v.clips.into_iter().map(|(name, duration)| ClipRow { name: name.into(), duration: duration.into() }).collect::<Vec<_>>());
}

/// The App wired to a real `Session` like the glue does; every callback is also logged.
struct Rig {
    f: Fixture,
    session: Rc<RefCell<Session>>,
    log: Rc<RefCell<Vec<String>>>,
}

impl Rig {
    fn new(light: bool, w: u32, h: u32, clips: &[(&str, f64)]) -> Rig {
        let f = Fixture::sized(light, w, h);
        let session = Rc::new(RefCell::new(session(clips)));
        let log = Rc::new(RefCell::new(Vec::new()));
        let segs = Rc::new(VecModel::<TimelineSeg>::default());
        let cl = Rc::new(VecModel::<ClipRow>::default());
        f.ui.set_segments(ModelRc::from(segs.clone()));
        f.ui.set_clips(ModelRc::from(cl.clone()));
        f.ui.set_page(4);
        refresh(&f.ui, &session.borrow(), &segs, &cl);
        // each handler: log it, apply it to the session, refresh
        macro_rules! wire {
            ($on:ident, |$s:ident $(, $a:ident)*| $body:expr, $msg:expr) => {{
                let (session, log, segs, cl, weak) = (session.clone(), log.clone(), segs.clone(), cl.clone(), f.ui.as_weak());
                f.ui.$on(move |$($a),*| {
                    log.borrow_mut().push($msg($($a),*));
                    let $s = &mut *session.borrow_mut();
                    let _ = $body;
                    if let Some(ui) = weak.upgrade() {
                        refresh(&ui, $s, &segs, &cl);
                    }
                });
            }};
        }
        wire!(on_seek, |s, fr| seek_fraction(s, fr), |fr: f32| format!("seek {fr:.3}"));
        wire!(on_step_playhead, |s, d| step_playhead(s, f64::from(d)), |d: f32| format!("step {d:.1}"));
        wire!(on_split, |s| s.split_at_playhead(), || "split".to_string());
        wire!(
            on_remove_segment,
            |s, i| usize::try_from(i).map(|i| s.remove_segment(i)),
            |i: i32| format!("remove-segment {i}")
        );
        wire!(
            on_trim_segment,
            |s, i, start, fr| usize::try_from(i).map(|i| trim_to_fraction(s, i, start, fr)),
            |i: i32, start: bool, fr: f32| format!("trim {i} {} {fr:.3}", if start { "start" } else { "end" })
        );
        wire!(on_undo_cuts, |s| s.undo_cuts(), || "undo".to_string());
        wire!(on_select_clip, |s, i| s.select(i as usize), |i: i32| format!("select {i}"));
        wire!(on_remove_clip, |s, i| s.remove_clip(i as usize), |i: i32| format!("remove-clip {i}"));
        wire!(on_move_clip, |s, a, b| s.move_clip(a as usize, b as usize), |a: i32, b: i32| format!("move {a} {b}"));
        let l = log.clone();
        f.ui.on_add_clips(move || l.borrow_mut().push("add".into()));
        Rig { f, session, log }
    }
    fn log(&self) -> Vec<String> {
        self.log.borrow().clone()
    }
    fn take_log(&self) -> Vec<String> {
        std::mem::take(&mut *self.log.borrow_mut())
    }
    fn segs(&self) -> Vec<(f32, f32)> {
        view(&self.session.borrow()).segments
    }
}

fn is_blue(p: [u8; 3]) -> bool {
    p[2] as i32 > p[0] as i32 + 60
}

fn row(name: &str) -> VideoRow {
    VideoRow { name: name.into(), size: "1.0 MB".into(), date: "2026-10-24 03:31".into(), deleting: false }
}

fn rows(names: &[&str]) -> ModelRc<VideoRow> {
    ModelRc::new(VecModel::from(names.iter().map(|n| row(n)).collect::<Vec<_>>()))
}

#[test]
fn editor_nav_enabled_and_opens_empty_state() {
    let f = Fixture::new(true);
    assert_eq!(f.ui.get_page(), 0);
    f.click_at(f.ui.get_editor_at());
    assert_eq!(f.ui.get_page(), 4, "the Editor nav row must navigate");
    f.shot();
    assert!(!f.ui.get_editor_open());
    assert!(f.ui.get_ed_empty_visible());
    // hovering the nav row shows no "Not available yet" hint
    let p = f.ui.get_editor_at();
    hover(&f.win, p.x, p.y);
    f.shot();
    assert!(!f.tip().0, "Editor row is not faded any more: {:?}", f.tip());
    // the empty state offers Add files; the editing controls are not reachable
    let adds = Rc::new(RefCell::new(0));
    let a = adds.clone();
    f.ui.on_add_clips(move || *a.borrow_mut() += 1);
    let splits = Rc::new(RefCell::new(0));
    let s = splits.clone();
    f.ui.on_split(move || *s.borrow_mut() += 1);
    f.click_at(f.ui.get_ed_empty_add_at());
    assert_eq!(*adds.borrow(), 1);
    f.click_at(f.ui.get_ed_split_at());
    f.click_at(f.ui.get_ed_add_at());
    assert_eq!((*splits.borrow(), *adds.borrow()), (0, 1), "hidden controls must not react");
    // editing is allowed while recording: the row still navigates
    let f = Fixture::new(false);
    f.ui.set_recording(true);
    f.click_at(f.ui.get_editor_at());
    assert_eq!(f.ui.get_page(), 4);
    // ... but not while a start/stop is in flight, like every other page
    let f = Fixture::new(false);
    f.ui.set_busy(true);
    f.click_at(f.ui.get_editor_at());
    assert_eq!(f.ui.get_page(), 0);
}

#[test]
fn page_shows_empty_state_or_editor_by_editor_open() {
    let f = Fixture::new(true);
    f.ui.set_page(4);
    f.shot();
    assert!(f.ui.get_ed_empty_visible());
    f.ui.set_editor_open(true);
    f.shot();
    assert!(!f.ui.get_ed_empty_visible());
    assert!(f.ui.get_ed_preview_placeholder(), "no image yet: the placeholder shows");
    assert_eq!(f.ui.get_ed_preview_text().as_str(), "No preview yet");
    assert!(!f.ui.get_ed_export_enabled(), "Export lands in a later step");
    f.ui.set_preview_image(slint::Image::from_rgb8(slint::SharedPixelBuffer::<slint::Rgb8Pixel>::new(4, 4)));
    f.shot();
    assert!(!f.ui.get_ed_preview_placeholder());
}

#[test]
fn edit_from_videos_opens_editor_page() {
    let f = Fixture::new(true);
    f.ui.set_page(0);
    f.ui.set_home_tab(1);
    f.ui.set_videos(rows(&["a.mp4", "b.mp4"]));
    let edited = Rc::new(RefCell::new(Vec::<(i32, String)>::new()));
    let e = edited.clone();
    f.ui.on_edit_video(move |i, name| e.borrow_mut().push((i, name.to_string())));
    f.shot();
    // nothing selected: Edit is disabled
    assert!(!f.ui.get_vid_edit_enabled());
    f.click_at(f.ui.get_vid_edit_at());
    assert!(edited.borrow().is_empty());
    // select row 1: Edit is enabled and reports index and name (Rust re-resolves both)
    f.click_at(f.ui.invoke_video_row_at(1));
    assert!(f.ui.get_vid_edit_enabled());
    f.click_at(f.ui.get_vid_edit_at());
    assert_eq!(*edited.borrow(), [(1, "b.mp4".to_string())]);
    // no "Not available yet" hint on an enabled Edit
    let p = f.ui.get_vid_edit_at();
    hover(&f.win, p.x, p.y);
    f.shot();
    assert!(!f.tip().0);
    // the glue then sets page 4: the editor page replaces Home
    f.ui.set_page(4);
    f.shot();
    assert!(f.ui.get_ed_empty_visible() || f.ui.get_editor_open());
    // the recording in progress, a file being deleted and a busy recorder cannot be edited
    let f = Fixture::new(true);
    f.ui.set_home_tab(1);
    f.ui.set_videos(rows(&["a.mp4", "b.mp4"]));
    f.ui.set_recording_name("b.mp4".into());
    f.shot();
    f.click_at(f.ui.invoke_video_row_at(1));
    assert!(!f.ui.get_vid_edit_enabled(), "the file being recorded");
    let p = f.ui.get_vid_edit_at();
    hover(&f.win, p.x, p.y);
    f.shot();
    assert_eq!(f.tip(), (true, "Being recorded".to_string()));
    f.click_at(f.ui.invoke_video_row_at(0));
    assert!(f.ui.get_vid_edit_enabled());
    f.ui.set_busy(true);
    f.shot();
    assert!(!f.ui.get_vid_edit_enabled(), "busy start/stop");
}

#[test]
fn timeline_click_seeks_and_split_makes_two_blocks() {
    let r = Rig::new(true, W, H, &[("C:/v/a.mp4", 10.0)]);
    let f = &r.f;
    f.shot();
    // one block over the whole track
    let (x, y) = f.at_fraction(0.5);
    assert!(is_blue(f.shot().pixel(x as u32, y as u32)));
    f.click_track(0.4);
    let log = r.take_log();
    assert_eq!(log.len(), 1, "{log:?}");
    let seek: f32 = log[0].trim_start_matches("seek ").parse().expect("seek fraction");
    assert!((seek - 0.4).abs() < 0.01, "click at 40% sought {seek}");
    assert!((f.ui.get_playhead() - 0.4).abs() < 0.01);
    assert_eq!(f.ui.get_playhead_text().as_str(), "0:04.0");
    // the playhead line is drawn where the click was
    let (px, _) = f.at_fraction(0.4);
    assert!((f.ui.get_ed_playhead_x() - px).abs() < 3.0, "playhead at {} want {px}", f.ui.get_ed_playhead_x());
    f.click_at(f.ui.get_ed_split_at());
    assert_eq!(r.log(), ["split"]);
    assert_eq!(f.ui.get_segments().row_count(), 2);
    let segs = r.segs();
    assert!((segs[0].1 - 0.4).abs() < 0.01 && (segs[1].0 - 0.4).abs() < 0.01, "{segs:?}");
    // two blocks: the block colour on both sides of the cut, a different pixel column at the cut itself
    let shot = f.shot();
    let (cx, cy) = f.at_fraction(segs[0].1);
    let (lx, _) = f.at_fraction(0.2);
    let (rx, _) = f.at_fraction(0.7);
    assert!(is_blue(shot.pixel(lx as u32, cy as u32)) && is_blue(shot.pixel(rx as u32, cy as u32)));
    let inside = shot.pixel(lx as u32, cy as u32);
    let cut: Vec<[u8; 3]> = (cx as u32 - 2..=cx as u32 + 2).map(|x| shot.pixel(x, cy as u32)).collect();
    assert!(cut.iter().any(|p| *p != inside), "no visible cut between the two blocks: {cut:?}");
    // splitting in a gap-free spot twice is refused by the session; the UI stays consistent
    f.click_at(f.ui.get_ed_split_at());
    assert_eq!(f.ui.get_segments().row_count(), 2);
}

#[test]
fn trim_handle_drag_changes_segment() {
    let r = Rig::new(true, W, H, &[("C:/v/a.mp4", 10.0)]);
    let f = &r.f;
    f.shot();
    // no handles while the part under the playhead is the only one? they show on the part under the playhead
    assert!(f.ui.get_ed_handles_visible());
    r.session.borrow_mut().set_playhead(4.0);
    r.f.click_track(0.4); // seek (also focuses)
    f.click_at(f.ui.get_ed_split_at());
    r.take_log();
    // playhead sits on the cut: the part to its right (index 1) carries the handles
    assert_eq!(f.ui.get_playhead_seg(), 1);
    let segs = r.segs();
    assert_eq!(segs.len(), 2);
    // drag the start handle of part 1 from 0.4 to 0.5
    f.drag_track(segs[1].0, &[0.45, 0.5]);
    let log = r.take_log();
    assert!(log.len() >= 2 && log.iter().all(|l| l.starts_with("trim 1 start ")), "{log:?}");
    let last: f32 = log.last().expect("log").rsplit(' ').next().expect("frac").parse().expect("number");
    assert!((last - 0.5).abs() < 0.01, "last trim fraction {last}");
    assert!((r.segs()[1].0 - 0.5).abs() < 0.01, "{:?}", r.segs());
    assert!((r.segs()[0].1 - 0.4).abs() < 0.01, "the neighbour does not move");
    // the playhead followed the handle, so the handles stayed on part 1: now its end handle, 1.0 to 0.9
    assert_eq!(f.ui.get_playhead_seg(), 1);
    let seg_end = r.segs()[1].1;
    f.drag_track(seg_end, &[0.95, 0.9]);
    let log = r.take_log();
    assert!(!log.is_empty() && log.iter().all(|l| l.starts_with("trim 1 end ")), "{log:?}");
    assert!((r.segs()[1].1 - 0.9).abs() < 0.01, "{:?}", r.segs());
    // pressing away from both handles seeks instead
    f.drag_track(0.2, &[0.25]);
    let log = r.take_log();
    assert!(log.iter().all(|l| l.starts_with("seek ")), "{log:?}");
    assert!((r.session.borrow().playhead() - 2.5).abs() < 0.05, "the press away from the handles moved the playhead");
}

/// Presses at `from`, moves through `to` one step at a time and checks after each move.
fn drag_steps(f: &Fixture, from: f32, to: &[f32], mut check: impl FnMut(f32)) {
    let (x, y) = f.at_fraction(from);
    let pos = |x: f32| slint::LogicalPosition::new(x, y);
    f.win.dispatch_event(WindowEvent::PointerMoved { position: pos(x) });
    f.win.dispatch_event(WindowEvent::PointerPressed { position: pos(x), button: PointerEventButton::Left });
    let mut last = x;
    for &t in to {
        last = f.at_fraction(t).0;
        f.win.dispatch_event(WindowEvent::PointerMoved { position: pos(last) });
        f.shot();
        check(t);
    }
    f.win.dispatch_event(WindowEvent::PointerReleased { position: pos(last), button: PointerEventButton::Left });
    f.shot();
}

#[test]
fn dragging_a_handle_past_the_playhead_keeps_the_handles() {
    // a fresh single-part clip, playhead at 0: drag the start handle right in steps
    let r = Rig::new(true, W, H, &[("C:/v/a.mp4", 10.0)]);
    let f = &r.f;
    f.shot();
    assert_eq!((f.ui.get_playhead(), f.ui.get_playhead_seg()), (0.0, 0));
    let mut last = 0.0f32;
    drag_steps(f, 0.0, &[0.1, 0.3, 0.55, 0.8], |t| {
        assert!(f.ui.get_ed_handles_visible(), "handles vanished at {t}");
        let start = r.segs()[0].0;
        assert!((start - t).abs() < 0.01, "the part start is {start}, the handle was dragged to {t}");
        assert!(start > last, "the part keeps shrinking");
        last = start;
    });
    assert_eq!(f.ui.get_segments().row_count(), 1);
    // the end handle, symmetric: playhead at the end, drag left in steps
    let r = Rig::new(true, W, H, &[("C:/v/a.mp4", 10.0)]);
    let f = &r.f;
    f.shot();
    f.click_track(1.0);
    r.take_log();
    assert_eq!(f.ui.get_playhead_seg(), 0);
    let mut last = 1.0f32;
    drag_steps(f, 1.0, &[0.9, 0.6, 0.35, 0.15], |t| {
        assert!(f.ui.get_ed_handles_visible(), "handles vanished at {t}");
        let end = r.segs()[0].1;
        assert!((end - t).abs() < 0.01, "the part end is {end}, the handle was dragged to {t}");
        assert!(end < last, "the part keeps shrinking");
        last = end;
    });
}

#[test]
fn replace_confirmation_dialog_texts_and_outcomes() {
    let f = Fixture::new(true);
    let (kept, replaced) = (Rc::new(RefCell::new(0)), Rc::new(RefCell::new(0)));
    let (k, p) = (kept.clone(), replaced.clone());
    f.ui.on_replace_edit_cancelled(move || *k.borrow_mut() += 1);
    f.ui.on_replace_edit_confirmed(move || *p.borrow_mut() += 1);
    // closed: its buttons are not reachable
    f.click_at(f.ui.get_ed_replace_keep_at());
    assert_eq!((*kept.borrow(), *replaced.borrow()), (0, 0));
    let open = || {
        f.ui.set_replace_edit_open(true);
        f.shot();
    };
    open();
    assert_eq!(f.ui.get_ed_replace_title().as_str(), "Replace the current edit?");
    assert_eq!(f.ui.get_ed_replace_message().as_str(), "Your cuts and changes will be lost.");
    assert_eq!((f.ui.get_ed_replace_keep_text().as_str(), f.ui.get_ed_replace_confirm_text().as_str()), ("Keep editing", "Replace"));
    assert!(!f.ui.get_ed_replace_focused(), "focus starts on Keep editing");
    // Keep editing
    f.click_at(f.ui.get_ed_replace_keep_at());
    assert_eq!((*kept.borrow(), *replaced.borrow(), f.ui.get_replace_edit_open()), (1, 0, false));
    // Replace
    open();
    f.click_at(f.ui.get_ed_replace_confirm_at());
    assert_eq!((*kept.borrow(), *replaced.borrow(), f.ui.get_replace_edit_open()), (1, 1, false));
    // Escape keeps the edit
    open();
    key(&f.win, Key::Escape);
    f.shot();
    assert_eq!((*kept.borrow(), *replaced.borrow(), f.ui.get_replace_edit_open()), (2, 1, false));
    // Enter on the default focus keeps it too; Tab then Enter replaces
    open();
    key(&f.win, "
");
    f.shot();
    assert_eq!((*kept.borrow(), *replaced.borrow()), (3, 1));
    open();
    key(&f.win, Key::Tab);
    key(&f.win, "
");
    f.shot();
    assert_eq!((*kept.borrow(), *replaced.borrow()), (3, 2));
}

#[test]
fn placeholder_cards_say_not_available_yet_and_compact_buttons_have_labels() {
    let r = Rig::new(true, W, H, &[("C:/v/a.mp4", 10.0)]);
    let f = &r.f;
    f.shot();
    let p = f.ui.get_ed_adjust_card_at();
    hover(&f.win, p.x, p.y);
    f.shot();
    assert_eq!(f.tip(), (true, "Not available yet".to_string()));
    // wide: full labels; at the minimum size short labels, no icon-only buttons, and they stay inside the column
    assert_eq!((f.ui.get_ed_split_text().as_str(), f.ui.get_ed_remove_text().as_str(), f.ui.get_ed_undo_text().as_str()), ("Split", "Remove part", "Undo cuts"));
    for light in [true, false] {
        let small = Rig::new(light, 640, 480, &[("C:/v/a.mp4", 10.0)]);
        small.f.shot();
        let ui = &small.f.ui;
        assert_eq!((ui.get_ed_split_text().as_str(), ui.get_ed_remove_text().as_str(), ui.get_ed_undo_text().as_str()), ("Split", "Remove", "Undo"));
        let column_right = ui.get_ed_track_left() + ui.get_ed_track_width() + 8.0;
        assert!(ui.get_ed_controls_right() <= column_right, "buttons end at {} past the column at {column_right}", ui.get_ed_controls_right());
    }
}

#[test]
fn remove_segment_shows_gap_and_updates_duration_text() {
    let r = Rig::new(true, W, H, &[("C:/v/a.mp4", 10.0)]);
    let f = &r.f;
    {
        let mut s = r.session.borrow_mut();
        for t in [3.0, 6.0] {
            s.set_playhead(t);
            assert_eq!(s.split_at_playhead(), Ok(()));
        }
        s.set_playhead(4.5);
    }
    // the rig refreshes on callbacks only: a click on the track lands on the same spot and refreshes
    f.shot();
    f.click_track(0.45);
    r.take_log();
    assert_eq!(f.ui.get_segments().row_count(), 3);
    assert_eq!(f.ui.get_playhead_seg(), 1);
    f.click_at(f.ui.get_ed_remove_at());
    assert_eq!(r.log(), ["remove-segment 1"]);
    assert_eq!(f.ui.get_segments().row_count(), 2);
    assert_eq!(f.ui.get_duration_text().as_str(), "0:07.0");
    assert!(f.ui.get_ed_readout().as_str().ends_with("/ 0:07.0"), "{}", f.ui.get_ed_readout());
    // the removed part is a gap: not the block colour, while both neighbours are
    let shot = f.shot();
    let y = f.at_fraction(0.0).1 as u32;
    let at = |fr: f32| shot.pixel(f.at_fraction(fr).0 as u32, y);
    assert!(is_blue(at(0.15)) && is_blue(at(0.8)), "kept parts");
    let gap: Vec<[u8; 3]> = [0.34, 0.4, 0.45, 0.5, 0.55].iter().map(|f| at(*f)).collect();
    assert!(gap.iter().filter(|p| !is_blue(**p)).count() >= 4, "gap is not drawn as a gap: {gap:?}");
    // playhead is in the gap: Remove part is disabled
    let b = r.log().len();
    f.click_at(f.ui.get_ed_remove_at());
    assert_eq!(r.log().len(), b, "no part under the playhead");
    // Undo cuts brings the part back
    r.take_log();
    f.click_at(f.ui.get_ed_undo_at());
    assert_eq!(r.log(), ["undo"]);
    assert_eq!(f.ui.get_segments().row_count(), 1);
    assert_eq!(f.ui.get_duration_text().as_str(), "0:10.0");
    // nothing to undo and one part left: both buttons are inert
    r.take_log();
    f.click_at(f.ui.get_ed_undo_at());
    f.click_at(f.ui.get_ed_remove_at());
    assert!(r.log().is_empty(), "{:?}", r.log());
}

#[test]
fn keyboard_s_splits_delete_removes_arrows_seek() {
    let r = Rig::new(true, W, H, &[("C:/v/a.mp4", 10.0)]);
    let f = &r.f;
    let press = |text: slint::SharedString| {
        key(&f.win, text);
        f.shot();
    };
    // keys do nothing until the timeline has focus
    press("s".into());
    assert!(r.log().is_empty(), "{:?}", r.log());
    f.click_track(0.5);
    assert_eq!(r.take_log().len(), 1);
    press("s".into());
    assert_eq!(r.take_log(), ["split"]);
    assert_eq!(f.ui.get_segments().row_count(), 2);
    press("S".into());
    assert_eq!(r.take_log(), ["split"], "capital S too");
    press(Key::RightArrow.into());
    press(Key::LeftArrow.into());
    assert_eq!(r.take_log(), ["step 0.1", "step -0.1"]);
    // Shift+arrow: one second
    f.win.dispatch_event(WindowEvent::KeyPressed { text: Key::Shift.into() });
    press(Key::RightArrow.into());
    press(Key::LeftArrow.into());
    f.win.dispatch_event(WindowEvent::KeyReleased { text: Key::Shift.into() });
    assert_eq!(r.take_log(), ["step 1.0", "step -1.0"]);
    press(Key::Home.into());
    assert_eq!(r.take_log(), ["seek 0.000"]);
    assert_eq!(r.session.borrow().playhead(), 0.0);
    press(Key::End.into());
    assert_eq!(r.take_log(), ["seek 1.000"]);
    assert_eq!(r.session.borrow().playhead(), 10.0);
    // Delete / Backspace remove the part under the playhead (the last part now)
    let n = f.ui.get_segments().row_count();
    press(Key::Delete.into());
    assert_eq!(r.take_log(), [format!("remove-segment {}", n - 1)]);
    assert_eq!(f.ui.get_segments().row_count(), n - 1);
    // the playhead is now in a gap: Delete and Backspace do nothing
    press(Key::Backspace.into());
    assert!(r.log().is_empty(), "{:?}", r.log());
    // Backspace removes when a part is under the playhead: cut the one part in two, remove the right one
    f.click_track(0.25);
    press("s".into());
    r.take_log();
    assert_eq!(f.ui.get_segments().row_count(), 2);
    press(Key::Backspace.into());
    assert_eq!(r.take_log(), ["remove-segment 1"]);
    // the last remaining part cannot be removed
    assert_eq!(f.ui.get_segments().row_count(), 1);
    press(Key::Home.into());
    r.take_log();
    press(Key::Delete.into());
    assert!(r.log().is_empty());
    // other keys are not handled
    press("x".into());
    assert!(r.log().is_empty());
}

#[test]
fn clip_strip_add_remove_reorder_select() {
    // wide enough to show all three cards (the strip scrolls when they do not fit)
    let r = Rig::new(true, 1100, 600, &[("C:/v/a.mp4", 10.0), ("C:/v/b.mp4", 20.0), ("C:/v/c.mp4", 30.0)]);
    let f = &r.f;
    f.shot();
    let names: Vec<String> = f.ui.get_clips().iter().map(|c| format!("{} {}", c.name, c.duration)).collect();
    assert_eq!(names, ["a.mp4 0:10.0", "b.mp4 0:20.0", "c.mp4 0:30.0"]);
    f.click_at(f.ui.get_ed_add_at());
    assert_eq!(r.take_log(), ["add"]);
    // select a card
    assert_eq!(f.ui.get_selected_clip(), 0);
    f.click_at(f.ui.invoke_ed_card_at(2));
    assert_eq!(r.take_log(), ["select 2"]);
    assert_eq!(f.ui.get_selected_clip(), 2);
    // reorder: card 1 left then right
    f.click_at(f.ui.invoke_ed_card_left_at(1));
    assert_eq!(r.take_log(), ["move 1 0"]);
    let order: Vec<String> = f.ui.get_clips().iter().map(|c| c.name.to_string()).collect();
    assert_eq!(order, ["b.mp4", "a.mp4", "c.mp4"]);
    f.click_at(f.ui.invoke_ed_card_right_at(1));
    assert_eq!(r.take_log(), ["move 1 2"]);
    // the first card cannot move left, the last cannot move right
    f.click_at(f.ui.invoke_ed_card_left_at(0));
    f.click_at(f.ui.invoke_ed_card_right_at(2));
    assert!(r.log().is_empty(), "{:?}", r.log());
    // remove
    f.click_at(f.ui.invoke_ed_card_remove_at(1));
    assert_eq!(r.take_log(), ["remove-clip 1"]);
    assert_eq!(f.ui.get_clips().row_count(), 2);
    // the last clip cannot be removed
    f.click_at(f.ui.invoke_ed_card_remove_at(1));
    assert_eq!(r.take_log(), ["remove-clip 1"]);
    assert_eq!(f.ui.get_clips().row_count(), 1);
    f.click_at(f.ui.invoke_ed_card_remove_at(0));
    assert!(r.log().is_empty(), "{:?}", r.log());
}

/// What the glue does with a probe result that comes back on a worker (real sessions, fake probe data).
fn land(loader: &mut Loader, session: &mut Option<Session>, t: recorder::editor::open::Ticket, path: &str, dur: f64) -> bool {
    match loader.land(t, session.is_some()) {
        Landing::Drop => false,
        Landing::Open => {
            *session = Session::open(path.into(), info(dur)).ok();
            loader.opened(t);
            true
        }
        Landing::Add => session.as_mut().is_some_and(|s| s.add_clip(path.into(), info(dur)).is_ok()),
    }
}

#[test]
fn late_probe_for_replaced_clip_is_ignored() {
    let mut loader = Loader::default();
    let mut session: Option<Session> = None;
    let first = loader.begin_replace(); // Edit on a.mp4 ...
    let second = loader.begin_replace(); // ... then on b.mp4 before a.mp4's probe returned
    assert!(land(&mut loader, &mut session, second, "b.mp4", 5.0));
    assert!(!land(&mut loader, &mut session, first, "a.mp4", 9.0), "the late result of the replaced open must be ignored");
    let names: Vec<String> = session.as_ref().expect("session").clip_list().into_iter().map(|c| c.0).collect();
    assert_eq!(names, ["b.mp4"]);
    // an Add files pick made for this session joins it; one made for an older session does not
    let add = loader.begin_add();
    assert!(land(&mut loader, &mut session, add, "c.mp4", 3.0));
    let _ = loader.begin_replace();
    assert!(!land(&mut loader, &mut session, add, "d.mp4", 3.0));
    assert_eq!(session.as_ref().expect("session").clip_count(), 2);
}

#[test]
fn render_editor_light_dark() {
    for (name, light) in [("light", true), ("dark", false)] {
        // empty state
        let f = Fixture::new(light);
        f.ui.set_page(4);
        let empty = f.shot();
        assert!(f.ui.get_ed_empty_visible());
        empty.save_png(&format!("editor-empty-{name}"));
        // the "Replace the current edit?" question over the page
        f.ui.set_replace_edit_open(true);
        f.shot().save_png(&format!("editor-replace-{name}"));
        f.ui.set_replace_edit_open(false);
        // loaded: 3 parts with a gap, 3 clips, preview placeholder
        let r = Rig::new(light, W, H, &[("C:/Videos/2026-10-24 03-31-12.mp4", 12.5), ("C:/Videos/intro.mp4", 4.0), ("C:/Videos/a-rather-long-recording-name.mkv", 75.0)]);
        {
            let mut s = r.session.borrow_mut();
            for t in [3.0, 6.0, 9.0] {
                s.set_playhead(t);
                assert_eq!(s.split_at_playhead(), Ok(()));
            }
            assert_eq!(s.remove_segment(1), Ok(()));
            s.set_playhead(7.4);
        }
        r.f.click_track(0.59);
        r.f.ui.set_preview_note("Preview shows the unadjusted frame".into());
        let loaded = r.f.shot();
        assert!(r.f.ui.get_ed_preview_placeholder());
        assert_eq!(r.f.ui.get_segments().row_count(), 3);
        loaded.save_png(&format!("editor-loaded-{name}"));
        assert!(luma_mean(&loaded) != luma_mean(&empty));
        // minimum window size: nothing overflows the window
        let r = Rig::new(light, 640, 480, &[("C:/Videos/2026-10-24 03-31-12.mp4", 12.5), ("C:/Videos/intro.mp4", 4.0), ("C:/Videos/a-rather-long-recording-name.mkv", 75.0)]);
        {
            let mut s = r.session.borrow_mut();
            for t in [3.0, 6.0] {
                s.set_playhead(t);
                assert_eq!(s.split_at_playhead(), Ok(()));
            }
            assert_eq!(s.remove_segment(1), Ok(()));
        }
        r.f.click_track(0.7);
        let small = r.f.shot();
        small.save_png(&format!("editor-loaded-640x480-{name}"));
        let ui = &r.f.ui;
        assert!(ui.get_ed_split_at().x > 0.0 && ui.get_ed_undo_at().x < 640.0, "controls inside the window");
        assert!(ui.get_ed_track_left() + ui.get_ed_track_width() <= 640.0);
        assert!(ui.get_ed_export_at().y < 480.0 && ui.get_ed_add_at().y < 480.0, "bottom rows inside the window");
        // the empty state at the minimum size
        let f = Fixture::sized(light, 640, 480);
        f.ui.set_page(4);
        f.shot().save_png(&format!("editor-empty-640x480-{name}"));
    }
}

fn luma_mean(s: &Shot) -> u64 {
    s.mean_luma() as u64 * 1000 + (s.mean_luma().fract() * 1000.0) as u64
}

#[test]
#[ignore = "runs ffmpeg"]
fn open_probes_a_generated_clip() {
    let dir = common::scratch("editor-open");
    let clip = common::gen(&dir, "two.mp4", common::Spec::new(320, 180, 25, 2));
    let s = open_session_from_path(&clip).unwrap_or_else(|e| panic!("{e}"));
    let v = view(&s);
    assert_eq!(v.clips, vec![("two.mp4".to_string(), "0:02.0".to_string())]);
    assert_eq!(v.duration_text, "0:02.0");
    assert_eq!(v.segments, vec![(0.0, 1.0)]);
    // an unreadable file is reported with its name
    let bad = dir.join("not-a-video.mp4");
    assert!(std::fs::write(&bad, b"nope").is_ok());
    let e = open_session_from_path(&bad).err().unwrap_or_default();
    assert!(e.starts_with("Could not read not-a-video.mp4: "), "{e}");
}

#[test]
fn compare_button_holds_compare_original_only_while_pressed_and_needs_an_image() {
    let rig = Rig::new(true, W, H, &[("a.mp4", 10.0)]);
    let f = &rig.f;
    let seen = Rc::new(RefCell::new(Vec::<bool>::new()));
    let s = seen.clone();
    f.ui.on_compare_changed(move |on| s.borrow_mut().push(on));
    f.shot();
    assert!(!f.ui.get_ed_compare_enabled(), "no preview image: the button is disabled");
    let at = f.ui.get_ed_compare_at();
    let pos = slint::LogicalPosition::new(at.x, at.y);
    let press = |down: bool| {
        f.win.dispatch_event(WindowEvent::PointerMoved { position: pos });
        if down {
            f.win.dispatch_event(WindowEvent::PointerPressed { position: pos, button: PointerEventButton::Left });
        } else {
            f.win.dispatch_event(WindowEvent::PointerReleased { position: pos, button: PointerEventButton::Left });
        }
        f.shot();
    };
    press(true);
    assert!(!f.ui.get_compare_original(), "a disabled button holds nothing");
    press(false);
    assert!(seen.borrow().is_empty() && !f.ui.get_compare_original());
    // with a picture the button works while held
    f.ui.set_preview_image(slint::Image::from_rgba8(slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(4, 2)));
    f.shot();
    assert!(f.ui.get_ed_compare_enabled());
    press(true);
    assert!(f.ui.get_compare_original(), "held");
    assert_eq!(*seen.borrow(), [true]);
    press(false);
    assert!(!f.ui.get_compare_original(), "released");
    assert_eq!(*seen.borrow(), [true, false]);
    // dragging off the button while held and releasing elsewhere still ends it
    press(true);
    f.win.dispatch_event(WindowEvent::PointerMoved { position: slint::LogicalPosition::new(2.0, 2.0) });
    f.win.dispatch_event(WindowEvent::PointerReleased { position: slint::LogicalPosition::new(2.0, 2.0), button: PointerEventButton::Left });
    f.shot();
    assert!(!f.ui.get_compare_original());
    assert_eq!(*seen.borrow(), [true, false, true, false]);
}

#[test]
fn a_press_that_moves_on_the_timeline_is_a_scrub_that_ends_with_the_release() {
    let rig = Rig::new(true, W, H, &[("a.mp4", 10.0)]);
    let f = &rig.f;
    let ends = Rc::new(RefCell::new(Vec::<bool>::new()));
    let (e, ui) = (ends.clone(), f.ui.as_weak());
    f.ui.on_scrub_end(move || e.borrow_mut().push(ui.upgrade().is_some_and(|u| u.get_scrubbing())));
    // a click: pressed and released without moving: not a scrub
    f.click_track(0.3);
    assert!(!f.ui.get_scrubbing() && ends.borrow().is_empty());
    // a drag: scrubbing from the first move to the release, and the release announces the end (scrubbing already false)
    let seen = Rc::new(RefCell::new(Vec::<bool>::new()));
    let (s, ui) = (seen.clone(), f.ui.as_weak());
    f.ui.on_seek(move |_| s.borrow_mut().push(ui.upgrade().is_some_and(|u| u.get_scrubbing())));
    f.drag_track(0.2, &[0.3, 0.4, 0.5]);
    assert_eq!(seen.borrow().first(), Some(&false), "the press itself seeks once, before any move");
    assert!(seen.borrow()[1..].iter().all(|&b| b), "every seek after a move is part of a drag: {:?}", seen.borrow());
    assert_eq!(*ends.borrow(), [false]);
    assert!(!f.ui.get_scrubbing());
}

/// A frame of a generated 1280x720 testsrc2 clip, decoded by the library like the editor does.
fn real_preview_image(tag: &str) -> slint::Image {
    use recorder::editor::preview::load_frame;
    let dir = common::scratch(tag);
    let clip = common::gen(&dir, "frame.mp4", common::Spec::new(1280, 720, 25, 3));
    let cache = load_frame(&clip, 1.2, 960).unwrap_or_else(|e| panic!("{e}"));
    let mut dec = png::Decoder::new(std::io::Cursor::new(cache.png.as_slice()));
    dec.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = dec.read_info().unwrap_or_else(|e| panic!("{e}"));
    let mut raw = vec![0u8; reader.output_buffer_size().unwrap_or(0)];
    let info = reader.next_frame(&mut raw).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(info.color_type, png::ColorType::Rgb);
    let mut px = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(info.width, info.height);
    for (o, p) in px.make_mut_slice().iter_mut().zip(raw.chunks_exact(3)) {
        *o = slint::Rgba8Pixel::new(p[0], p[1], p[2], 255);
    }
    slint::Image::from_rgba8(px)
}

#[test]
#[ignore = "runs ffmpeg"]
fn render_editor_with_a_real_preview_frame() {
    for (name, light) in [("light", true), ("dark", false)] {
        let r = Rig::new(light, W, H, &[("C:/Videos/2026-10-24 03-31-12.mp4", 3.0)]);
        r.f.ui.set_preview_image(real_preview_image(&format!("editor-preview-{name}")));
        r.f.ui.set_preview_note("Noise reduction is not shown accurately in the preview. Export a short section to judge it.".into());
        r.f.click_track(0.4);
        let shot = r.f.shot();
        assert!(!r.f.ui.get_ed_preview_placeholder());
        assert!(r.f.ui.get_ed_compare_enabled());
        shot.save_png(&format!("editor-preview-{name}"));
        // busy marker with the note
        r.f.ui.set_preview_busy(true);
        r.f.shot().save_png(&format!("editor-preview-busy-{name}"));
    }
}

fn intersects(a: &(Pt, Pt), b: &(Pt, Pt)) -> bool {
    a.0.x < b.1.x && b.0.x < a.1.x && a.0.y < b.1.y && b.0.y < a.1.y
}

const NOISE_NOTE: &str = "Noise reduction is not shown accurately in the preview. Export a short section to judge it.";

#[test]
fn compare_button_is_beside_the_readout_not_on_the_picture() {
    for (w, h) in [(720, 520), (640, 480)] {
        let r = Rig::new(true, w, h, &[("a.mp4", 10.0)]);
        let ui = &r.f.ui;
        ui.set_preview_image(slint::Image::from_rgba8(slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(4, 2)));
        r.f.shot();
        let frame = (ui.get_ed_frame_tl(), ui.get_ed_frame_br());
        let button = (ui.get_ed_compare_tl(), ui.get_ed_compare_br());
        assert!(frame.1.x > frame.0.x + 100.0 && frame.1.y > frame.0.y + 40.0, "{w}x{h}: the picture area has a size");
        assert!(!intersects(&frame, &button), "{w}x{h}: the Compare button covers the picture: {frame:?} vs {button:?}");
        assert!(button.1.x <= frame.1.x + 1.0 && button.0.x >= frame.0.x, "{w}x{h}: it stays in the left column");
        assert!(button.0.y >= frame.1.y, "{w}x{h}: it is below the picture, in the readout row");
        assert!(ui.get_ed_compare_enabled());
        // the readout text is on the same row and the button is at its right
        let readout_y = ui.get_ed_track_top();
        assert!(button.1.y < readout_y, "{w}x{h}: above the timeline");
    }
}

#[test]
fn a_long_note_wraps_inside_the_pane_and_an_empty_one_takes_no_room() {
    for (w, h) in [(720, 520), (640, 480)] {
        let r = Rig::new(true, w, h, &[("a.mp4", 10.0)]);
        let ui = &r.f.ui;
        r.f.shot();
        let frame_empty = ui.get_ed_frame_br().y;
        ui.set_preview_note("Short".into());
        r.f.shot();
        let one_line = ui.get_ed_note_height();
        assert!(one_line > 4.0, "{w}x{h}: a line has a height");
        assert!(ui.get_ed_frame_br().y < frame_empty, "{w}x{h}: a note takes room from the picture");
        ui.set_preview_note(NOISE_NOTE.into());
        r.f.shot();
        let (tl, br) = (ui.get_ed_note_tl(), ui.get_ed_note_br());
        assert!(ui.get_ed_note_height() > one_line * 1.5, "{w}x{h}: the sentence wraps ({} vs one line {one_line})", ui.get_ed_note_height());
        let frame = (ui.get_ed_frame_tl(), ui.get_ed_frame_br());
        assert!(tl.x >= frame.0.x && br.x <= frame.1.x + 1.0, "{w}x{h}: inside the pane horizontally: {tl:?} {br:?} vs {frame:?}");
        assert!(tl.y >= frame.1.y, "{w}x{h}: under the picture");
        assert!(br.y <= ui.get_ed_compare_tl().y, "{w}x{h}: above the readout row ({} vs {})", br.y, ui.get_ed_compare_tl().y);
        ui.set_preview_busy(true);
        r.f.shot();
        assert!(ui.get_ed_note_br().x <= frame.1.x + 1.0 && ui.get_ed_note_height() > one_line * 1.5, "{w}x{h}: busy marker keeps the text inside");
        ui.set_preview_note("".into());
        r.f.shot();
        assert!((ui.get_ed_frame_br().y - frame_empty).abs() < 0.5, "{w}x{h}: an empty note takes no room");
    }
}
