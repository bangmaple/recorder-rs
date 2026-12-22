//! Offscreen tests of the Editor page in the real `ui/app.slint` (software renderer, no window, no sound).
//! The Rust glue (`src/ui/editor.rs`) lives in the binary crate, so these tests wire the same callbacks to a real
//! `Session` themselves (`Rig`), using the library helpers the glue uses (`view`, `seek_fraction`, ...).
//! One test (`open_probes_a_generated_clip`, ignored) needs ffmpeg/ffprobe on PATH.
mod common;
use common::ui::{capture, click, hover, install_platform, key, window, Shot};
use recorder::editor::adjust::Adjustments;
use recorder::editor::adjust_ui::{self, ADJ_FIELDS};
use recorder::editor::open::{open_session_from_path, Landing, Loader};
use recorder::editor::output_ui::{self, OutputDraftView};
use recorder::editor::probe::MediaInfo;
use recorder::editor::session::Session;
use recorder::editor::view::{seek_fraction, step_playhead, trim_to_fraction, view};
use slint::platform::software_renderer::MinimalSoftwareWindow;
use slint::platform::{Key, PointerEventButton, WindowEvent};
use slint::{Model, ModelRc, VecModel};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

slint::slint! {
    import { Palette } from "std-widgets.slint";
    import { App, Pt, VideoRow, ClipRow, TimelineSeg, Adj } from "../ui/app.slint";
    import { NotYetState } from "../ui/components/not-yet.slint";
    export { App, Pt, Palette, NotYetState, VideoRow, ClipRow, TimelineSeg, Adj }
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

/// The page's `Adj` for the session's adjustments (what the glue pushes).
fn adj_of(a: &Adjustments) -> Adj {
    Adj {
        exposure: a.exposure,
        highlights: a.highlights,
        shadows: a.shadows,
        contrast: a.contrast,
        brightness: a.brightness,
        black_point: a.black_point,
        saturation: a.saturation,
        vibrance: a.vibrance,
        warmth: a.warmth,
        tint: a.tint,
        sharpness: a.sharpness,
        definition: a.definition,
        noise_reduction: a.noise_reduction,
        vignette: a.vignette,
    }
}

/// What the glue reads back on `adjust-changed`: the page's `Adj` as engine values, inside their ranges.
fn adjustments_of(a: &Adj) -> Adjustments {
    adjust_ui::clamped(&Adjustments {
        exposure: a.exposure,
        highlights: a.highlights,
        shadows: a.shadows,
        contrast: a.contrast,
        brightness: a.brightness,
        black_point: a.black_point,
        saturation: a.saturation,
        vibrance: a.vibrance,
        warmth: a.warmth,
        tint: a.tint,
        sharpness: a.sharpness,
        definition: a.definition,
        noise_reduction: a.noise_reduction,
        vignette: a.vignette,
    })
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
    ui.set_adjust(adj_of(&s.adjust));
    segs.set_vec(v.segments.iter().map(|&(from, to)| TimelineSeg { from, to }).collect::<Vec<_>>());
    clips.set_vec(v.clips.into_iter().map(|(name, duration)| ClipRow { name: name.into(), duration: duration.into() }).collect::<Vec<_>>());
    push_output(ui, s);
}

/// The models side of the page that the glue (`src/ui/output.rs`) keeps: the folder it looks at and the download state.
struct Models {
    dir: PathBuf,
    downloading: bool,
    error: Option<String>,
}

thread_local! {
    static MODELS: RefCell<Models> = RefCell::new(Models { dir: std::env::temp_dir().join("ui_editor_no_models"), downloading: false, error: None });
}

/// What the glue's `push` does: the session's drafts and `output_ui::page_of` into the page.
fn push_output(ui: &App, s: &Session) {
    let (status, downloading, error) = MODELS.with(|m| {
        let m = m.borrow();
        (output_ui::model_status(&m.dir, s.sub_model), m.downloading, m.error.clone())
    });
    let p = output_ui::page_of(s, status, downloading, error.as_deref());
    let d = p.drafts;
    ui.set_out_fps_index(d.fps_index);
    ui.set_out_smooth(d.smooth);
    ui.set_out_res_index(d.res_index);
    ui.set_out_codec_index(d.codec_index);
    ui.set_out_quality_index(d.quality_index);
    ui.set_sub_mode_index(d.sub_mode_index);
    ui.set_sub_lang_index(d.sub_lang_index);
    ui.set_sub_model_index(d.sub_model_index);
    ui.set_out_estimate(p.estimate.into());
    ui.set_out_upscale(p.upscale);
    ui.set_sub_model_status(p.model_status.into());
    ui.set_sub_model_present(p.model_present);
    ui.set_sub_downloading(MODELS.with(|m| m.borrow().downloading));
    ui.set_sub_warning(p.warning.into());
    ui.set_sub_lang_lock(p.language_lock.into());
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
        // the Adjustments panel like the glue: a change is read into the session, a reset happens in the session and
        // the page gets the session's values back
        {
            let (session, log, segs, cl, weak) = (session.clone(), log.clone(), segs.clone(), cl.clone(), f.ui.as_weak());
            f.ui.on_adjust_changed(move || {
                log.borrow_mut().push("adjust-changed".into());
                if let Some(ui) = weak.upgrade() {
                    session.borrow_mut().adjust = adjustments_of(&ui.get_adjust());
                    refresh(&ui, &session.borrow(), &segs, &cl);
                }
            });
        }
        {
            let (session, log, segs, cl, weak) = (session.clone(), log.clone(), segs.clone(), cl.clone(), f.ui.as_weak());
            f.ui.on_reset_adjust(move |name| {
                log.borrow_mut().push(format!("reset {name}"));
                if let Some(ui) = weak.upgrade() {
                    adjust_ui::reset(&mut session.borrow_mut().adjust, name.as_str());
                    refresh(&ui, &session.borrow(), &segs, &cl);
                }
            });
        }
        // the Output and Subtitles cards like the glue: a pick is read into the session (not while exporting), then the
        // page shows the session's values again; the download buttons only log (the owner decides what they mean)
        {
            let (session, log, segs, cl, weak) = (session.clone(), log.clone(), segs.clone(), cl.clone(), f.ui.as_weak());
            f.ui.on_output_changed(move || {
                log.borrow_mut().push("output-changed".into());
                if let Some(ui) = weak.upgrade() {
                    if !ui.get_exporting() {
                        let v = OutputDraftView {
                            fps_index: ui.get_out_fps_index(),
                            smooth: ui.get_out_smooth(),
                            res_index: ui.get_out_res_index(),
                            codec_index: ui.get_out_codec_index(),
                            opus_index: 0,
                            quality_index: ui.get_out_quality_index(),
                            sub_mode_index: ui.get_sub_mode_index(),
                            sub_lang_index: ui.get_sub_lang_index(),
                            sub_model_index: ui.get_sub_model_index(),
                        };
                        output_ui::apply_output(&mut session.borrow_mut(), v);
                    }
                    refresh(&ui, &session.borrow(), &segs, &cl);
                }
            });
        }
        let l = log.clone();
        f.ui.on_download_model(move || l.borrow_mut().push("download-model".into()));
        let l = log.clone();
        f.ui.on_cancel_download(move || l.borrow_mut().push("cancel-download".into()));
        // the export bar: the glue owns what these mean, here they are only logged
        let l = log.clone();
        f.ui.on_start_export(move || l.borrow_mut().push("start-export".into()));
        let l = log.clone();
        f.ui.on_cancel_export(move || l.borrow_mut().push("cancel-export".into()));
        let l = log.clone();
        f.ui.on_reveal_export(move || l.borrow_mut().push("reveal-export".into()));
        MODELS.with(|m| {
            let mut m = m.borrow_mut();
            m.dir = std::env::temp_dir().join("ui_editor_no_models");
            m.downloading = false;
            m.error = None;
        });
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
    /// The session's value of slider `name`.
    fn adj(&self, name: &str) -> i32 {
        adjust_ui::get(&self.session.borrow().adjust, name).expect("a slider")
    }
    fn adj_all(&self) -> Adjustments {
        self.session.borrow().adjust.clone()
    }
    /// Sets slider `name` in the session and pushes it to the page, like Rust does (no callback fires).
    fn put(&self, name: &str, v: i32) {
        assert!(adjust_ui::set(&mut self.session.borrow_mut().adjust, name, v), "{name}");
        self.f.ui.set_adjust(adj_of(&self.session.borrow().adjust));
        self.f.shot();
    }
    fn put_all(&self, v: i32) {
        for (name, ..) in ADJ_FIELDS {
            assert!(adjust_ui::set(&mut self.session.borrow_mut().adjust, name, v));
        }
        self.f.ui.set_adjust(adj_of(&self.session.borrow().adjust));
        self.f.shot();
    }
    /// Scrolls the right column until slider row `i` is inside it (a layout pass first).
    fn reveal(&self, i: usize) {
        let ui = &self.f.ui;
        self.f.shot();
        let i = i as i32;
        let (top, bottom) = (ui.get_ed_adj_view_top(), ui.get_ed_adj_view_bottom());
        let (tl, br) = (ui.invoke_ed_adj_row_tl(i), ui.invoke_ed_adj_row_br(i));
        if tl.y < top + 2.0 || br.y > bottom - 2.0 {
            let lowest = -(ui.get_ed_adj_content_height() - (bottom - top)).max(0.0);
            ui.set_ed_adj_scroll_y((ui.get_ed_adj_scroll_y() - (tl.y - top - 4.0)).clamp(lowest, 0.0));
            self.f.shot();
        }
    }
    /// Window position at `r` (0..1 of the range) along slider `i`, scrolled into view.
    fn slider_pos(&self, i: usize, r: f32) -> (f32, f32) {
        self.reveal(i);
        let p = self.f.ui.invoke_ed_adj_slider_at(i as i32, r);
        (p.x, p.y)
    }
    fn click_slider(&self, i: usize, r: f32) {
        let (x, y) = self.slider_pos(i, r);
        click(&self.f.win, x, y);
        self.f.shot();
    }
    /// Two clicks in a row at a spot (no time passes between them: a double click).
    fn double_click(&self, x: f32, y: f32) {
        click(&self.f.win, x, y);
        click(&self.f.win, x, y);
        self.f.shot();
    }
    fn press(&self, text: impl Into<slint::SharedString>) {
        key(&self.f.win, text);
        self.f.shot();
    }
    fn shift(&self, down: bool) {
        let ev = if down { WindowEvent::KeyPressed { text: Key::Shift.into() } } else { WindowEvent::KeyReleased { text: Key::Shift.into() } };
        self.f.win.dispatch_event(ev);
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
    assert!(f.ui.get_ed_export_enabled(), "a session that can be exported has a live Export button");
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
fn compact_buttons_have_labels_and_stay_in_the_column() {
    let r = Rig::new(true, W, H, &[("C:/v/a.mp4", 10.0)]);
    let f = &r.f;
    f.shot();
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

// ---- Adjustments panel (Task 5) ----

impl Rig {
    /// Scrolls the right column until the point `at` returns is inside it, then returns the point.
    fn bring(&self, at: impl Fn(&App) -> Pt) -> (f32, f32) {
        let ui = &self.f.ui;
        self.f.shot();
        let (top, bottom) = (ui.get_ed_adj_view_top(), ui.get_ed_adj_view_bottom());
        let p = at(ui);
        if p.y < top + 8.0 || p.y > bottom - 8.0 {
            let lowest = -(ui.get_ed_adj_content_height() - (bottom - top)).max(0.0);
            ui.set_ed_adj_scroll_y((ui.get_ed_adj_scroll_y() - (p.y - top - 30.0)).clamp(lowest, 0.0));
            self.f.shot();
        }
        let p = at(ui);
        (p.x, p.y)
    }
    fn click_button(&self, at: impl Fn(&App) -> Pt) {
        let (x, y) = self.bring(at);
        click(&self.f.win, x, y);
        self.f.shot();
    }
    fn scroll_to_end(&self) {
        let ui = &self.f.ui;
        self.f.shot();
        ui.set_ed_adj_scroll_y(-(ui.get_ed_adj_content_height() - (ui.get_ed_adj_view_bottom() - ui.get_ed_adj_view_top())).max(0.0));
        self.f.shot();
    }
}

const EXPOSURE: usize = 0;
const HIGHLIGHTS: usize = 1;
const BLACK_POINT: usize = 5;
const TINT: usize = 9;
const SHARPNESS: usize = 10;
const VIGNETTE: usize = 13;

fn clip_rig() -> Rig {
    Rig::new(true, W, H, &[("C:/v/a.mp4", 10.0)])
}

#[test]
fn slider_ranges_match_engine() {
    let r = clip_rig();
    for (i, (name, _, min, max, _)) in ADJ_FIELDS.iter().enumerate() {
        // the two ends of the track
        r.click_slider(i, 0.0);
        assert_eq!(r.adj(name), *min, "{name}: left end");
        r.click_slider(i, 1.0);
        assert_eq!(r.adj(name), *max, "{name}: right end");
        // a drag that runs far past either end stays at the end
        let (x, y) = r.slider_pos(i, 0.5);
        let at = |x: f32| slint::LogicalPosition::new(x, y);
        r.f.win.dispatch_event(WindowEvent::PointerMoved { position: at(x) });
        r.f.win.dispatch_event(WindowEvent::PointerPressed { position: at(x), button: PointerEventButton::Left });
        r.f.win.dispatch_event(WindowEvent::PointerMoved { position: at(x - 3000.0) });
        assert_eq!(r.adj(name), *min, "{name}: dragged past the left end");
        r.f.win.dispatch_event(WindowEvent::PointerMoved { position: at(x + 3000.0) });
        assert_eq!(r.adj(name), *max, "{name}: dragged past the right end");
        r.f.win.dispatch_event(WindowEvent::PointerReleased { position: at(x + 3000.0), button: PointerEventButton::Left });
        r.f.shot();
        // the keyboard (the slider has focus now): the ends, and one more step past them changes nothing
        r.take_log();
        r.press(Key::Home);
        assert_eq!(r.adj(name), *min, "{name}: Home");
        r.take_log();
        r.press(Key::LeftArrow);
        r.f.win.dispatch_event(WindowEvent::KeyPressed { text: Key::Shift.into() });
        r.press(Key::LeftArrow);
        r.f.win.dispatch_event(WindowEvent::KeyReleased { text: Key::Shift.into() });
        assert_eq!((r.adj(name), r.take_log().len()), (*min, 0), "{name}: stepping past the minimum");
        r.press(Key::End);
        assert_eq!(r.adj(name), *max, "{name}: End");
        r.take_log();
        r.press(Key::RightArrow);
        assert_eq!((r.adj(name), r.take_log().len()), (*max, 0), "{name}: stepping past the maximum");
        // a value pushed through the property from outside the range (Rust never does that): the next user step lands inside it
        r.f.ui.set_adjust(adj_of(&Adjustments { exposure: 777, highlights: 777, shadows: 777, contrast: 777, brightness: 777, black_point: 777, saturation: 777, vibrance: 777, warmth: 777, tint: 777, sharpness: 777, definition: 777, noise_reduction: 777, vignette: 777 }));
        r.f.shot();
        assert!(r.take_log().is_empty(), "{name}: a push is not a user change");
        r.press(Key::RightArrow);
        assert_eq!(r.adj(name), *max, "{name}: a stale out-of-range value is clamped by the next step");
        r.f.ui.set_adjust(adj_of(&Adjustments { exposure: -777, highlights: -777, shadows: -777, contrast: -777, brightness: -777, black_point: -777, saturation: -777, vibrance: -777, warmth: -777, tint: -777, sharpness: -777, definition: -777, noise_reduction: -777, vignette: -777 }));
        r.f.shot();
        r.take_log();
        r.press(Key::LeftArrow);
        assert_eq!(r.adj(name), *min, "{name}: the same below the range");
        r.take_log();
    }
    // the glue's read-back clamps like the engine does
    assert_eq!(adjustments_of(&Adj { exposure: 500, sharpness: -20, ..Default::default() }), Adjustments { exposure: 100, ..Default::default() });
    // and the page shows the ranges: the first ten rows signed, the last four from 0
    r.reveal(0);
    r.click_slider(EXPOSURE, 1.0);
    assert_eq!(r.f.ui.invoke_ed_adj_row_value_text(EXPOSURE as i32).as_str(), "+100");
    r.click_slider(EXPOSURE, 0.0);
    assert_eq!(r.f.ui.invoke_ed_adj_row_value_text(EXPOSURE as i32).as_str(), "-100");
    r.click_slider(SHARPNESS, 1.0);
    assert_eq!(r.f.ui.invoke_ed_adj_row_value_text(SHARPNESS as i32).as_str(), "100");
}

#[test]
fn double_click_resets_one_slider() {
    let r = clip_rig();
    r.put("exposure", 40);
    r.put("tint", -20);
    r.put("sharpness", 15);
    r.take_log();
    // on the slider (the first click moves the value, the second one resets): ends at 0 with one reset
    let (x, y) = r.slider_pos(EXPOSURE, 0.9);
    r.double_click(x, y);
    assert_eq!(r.adj("exposure"), 0);
    assert_eq!(r.take_log().iter().filter(|l| l.as_str() == "reset exposure").count(), 1);
    assert_eq!((r.adj("tint"), r.adj("sharpness")), (-20, 15), "the other sliders stay");
    // on the number: only the reset
    r.reveal(TINT);
    let p = r.f.ui.invoke_ed_adj_value_at(TINT as i32);
    r.double_click(p.x, p.y);
    assert_eq!(r.take_log(), ["reset tint"]);
    assert_eq!((r.adj("tint"), r.adj("sharpness")), (0, 15));
    // a single click on the number changes nothing
    r.reveal(SHARPNESS);
    let p = r.f.ui.invoke_ed_adj_value_at(SHARPNESS as i32);
    click(&r.f.win, p.x, p.y);
    r.f.shot();
    assert!(r.take_log().is_empty());
    assert_eq!(r.adj("sharpness"), 15);
    r.double_click(p.x, p.y);
    assert_eq!((r.take_log(), r.adj("sharpness")), (vec!["reset sharpness".to_string()], 0));
    // an unchanged slider has nothing to reset: no callback
    let (x, y) = r.slider_pos(HIGHLIGHTS, 0.5);
    r.double_click(x, y);
    let p = r.f.ui.invoke_ed_adj_value_at(HIGHLIGHTS as i32);
    r.double_click(p.x, p.y);
    assert!(r.take_log().is_empty());
    // the page followed the session
    assert_eq!(r.f.ui.invoke_ed_adj_row_value_text(EXPOSURE as i32).as_str(), "0");
}

#[test]
fn section_and_all_reset() {
    let r = clip_rig();
    let busy = |r: &Rig| {
        r.put_all(30);
        r.take_log();
    };
    busy(&r);
    r.click_button(|ui| ui.get_ed_adj_light_reset_at());
    assert_eq!(r.take_log(), ["reset light"]);
    let a = r.adj_all();
    assert_eq!((a.exposure, a.highlights, a.shadows, a.contrast, a.brightness, a.black_point), (0, 0, 0, 0, 0, 0));
    assert_eq!((a.saturation, a.tint, a.sharpness, a.vignette), (30, 30, 30, 30));
    r.click_button(|ui| ui.get_ed_adj_color_reset_at());
    assert_eq!(r.take_log(), ["reset color"]);
    let a = r.adj_all();
    assert_eq!((a.saturation, a.vibrance, a.warmth, a.tint, a.sharpness, a.definition, a.noise_reduction, a.vignette), (0, 0, 0, 0, 30, 30, 30, 30));
    r.click_button(|ui| ui.get_ed_adj_detail_reset_at());
    assert_eq!(r.take_log(), ["reset detail"]);
    assert_eq!(r.adj_all(), Adjustments::default());
    // all at once
    busy(&r);
    r.click_button(|ui| ui.get_ed_adj_reset_all_at());
    assert_eq!(r.take_log(), ["reset all"]);
    assert_eq!(r.adj_all(), Adjustments::default());
    // the page shows it
    for i in 0..14 {
        assert_eq!(r.f.ui.invoke_ed_adj_row_value_text(i).as_str(), "0");
    }
    assert_eq!(r.f.ui.get_adjust().exposure, 0);
}

#[test]
fn reset_all_disabled_when_neutral() {
    let r = clip_rig();
    r.f.shot();
    let ui = &r.f.ui;
    assert!(!ui.get_ed_adj_reset_all_enabled());
    assert!(!ui.get_ed_adj_light_reset_enabled() && !ui.get_ed_adj_color_reset_enabled() && !ui.get_ed_adj_detail_reset_enabled());
    r.click_button(|ui| ui.get_ed_adj_reset_all_at());
    r.click_button(|ui| ui.get_ed_adj_light_reset_at());
    assert!(r.take_log().is_empty(), "a disabled button does nothing");
    // a slider in one section enables Reset all and that section only
    r.put("tint", 5);
    let ui = &r.f.ui;
    assert!(ui.get_ed_adj_reset_all_enabled());
    assert!((ui.get_ed_adj_color_reset_enabled(), ui.get_ed_adj_light_reset_enabled(), ui.get_ed_adj_detail_reset_enabled()) == (true, false, false));
    r.click_button(|ui| ui.get_ed_adj_detail_reset_at());
    assert!(r.take_log().is_empty(), "the neutral section's reset is disabled");
    r.click_button(|ui| ui.get_ed_adj_reset_all_at());
    assert_eq!(r.take_log(), ["reset all"]);
    assert!(!r.f.ui.get_ed_adj_reset_all_enabled(), "neutral again");
    // every slider counts, not only the first of a section
    for (name, ..) in ADJ_FIELDS {
        r.put(name, 1);
        assert!(r.f.ui.get_ed_adj_reset_all_enabled(), "{name}");
        r.put(name, 0);
        assert!(!r.f.ui.get_ed_adj_reset_all_enabled(), "{name}");
    }
}

#[test]
fn adjust_changed_emits_once_per_user_change_and_not_for_programmatic_updates() {
    let r = clip_rig();
    // a click: one
    r.click_slider(EXPOSURE, 0.75);
    assert_eq!(r.take_log(), ["adjust-changed"]);
    assert_eq!(r.adj("exposure"), 50);
    // the same spot again: the value does not change, nothing is announced
    r.click_slider(EXPOSURE, 0.75);
    assert!(r.take_log().is_empty());
    // a drag: one per new value, none for a move that stays on the value, none at the release
    let (x, y) = r.slider_pos(HIGHLIGHTS, 0.25);
    let at = |x: f32| slint::LogicalPosition::new(x, y);
    r.f.win.dispatch_event(WindowEvent::PointerMoved { position: at(x) });
    r.f.win.dispatch_event(WindowEvent::PointerPressed { position: at(x), button: PointerEventButton::Left });
    assert_eq!(r.take_log().len(), 1, "the press");
    let (x2, _) = r.slider_pos(HIGHLIGHTS, 0.5);
    r.f.win.dispatch_event(WindowEvent::PointerMoved { position: at(x2) });
    r.f.win.dispatch_event(WindowEvent::PointerMoved { position: at(x2) });
    assert_eq!(r.take_log().len(), 1, "a move to a new value, then a move that stays");
    r.f.win.dispatch_event(WindowEvent::PointerReleased { position: at(x2), button: PointerEventButton::Left });
    r.f.shot();
    assert!(r.take_log().is_empty(), "the release adds nothing");
    // each key press: one
    r.press(Key::RightArrow);
    r.press(Key::RightArrow);
    assert_eq!(r.take_log(), ["adjust-changed", "adjust-changed"]);
    // pushed values: none, however often and whatever they are
    r.f.ui.set_adjust(Adj { exposure: 10, tint: -30, vignette: 70, ..Default::default() });
    r.f.shot();
    r.f.ui.set_adjust(Adj { exposure: -10, ..Default::default() });
    r.f.shot();
    r.f.ui.set_exporting(true);
    r.f.ui.set_exporting(false);
    r.f.shot();
    assert!(r.take_log().is_empty(), "{:?}", r.log());
    // and the slider follows what was pushed
    assert_eq!(r.f.ui.invoke_ed_adj_row_value_text(EXPOSURE as i32).as_str(), "-10");
    // a reset is one `reset-adjust` and no `adjust-changed`
    r.put("vignette", 70);
    r.take_log();
    r.click_button(|ui| ui.get_ed_adj_reset_all_at());
    assert_eq!(r.take_log(), ["reset all"]);
    r.put("tint", 9);
    r.take_log();
    r.reveal(TINT);
    let p = r.f.ui.invoke_ed_adj_value_at(TINT as i32);
    r.double_click(p.x, p.y);
    assert_eq!(r.take_log(), ["reset tint"]);
    // the keyboard reset too
    r.put("shadows", 4);
    r.click_slider(2, 0.5); // focus it (the click lands on 0: that is one change)
    r.take_log();
    r.put("shadows", 4);
    r.press("0");
    assert_eq!(r.take_log(), ["reset shadows"]);
}

#[test]
fn sliders_locked_while_exporting() {
    let r = clip_rig();
    r.put("exposure", 40);
    r.put("sharpness", 10);
    r.click_slider(BLACK_POINT, 0.5); // focus a slider (no change: it is at 0), then lock
    r.take_log();
    assert!(r.f.ui.invoke_ed_adj_row_focused(BLACK_POINT as i32));
    let before = r.adj_all();
    r.f.ui.set_exporting(true);
    r.f.shot();
    // keys: nothing, with and without Shift
    for k in [Key::RightArrow, Key::LeftArrow, Key::UpArrow, Key::DownArrow, Key::Home, Key::End] {
        r.press(k);
    }
    r.press("0");
    r.shift(true);
    r.press(Key::RightArrow);
    r.shift(false);
    // pointer: a click, a drag, a double click on a slider and on a number
    for i in [EXPOSURE, BLACK_POINT, SHARPNESS, VIGNETTE] {
        r.click_slider(i, 0.9);
        let (x, y) = r.slider_pos(i, 0.2);
        let at = |x: f32| slint::LogicalPosition::new(x, y);
        r.f.win.dispatch_event(WindowEvent::PointerMoved { position: at(x) });
        r.f.win.dispatch_event(WindowEvent::PointerPressed { position: at(x), button: PointerEventButton::Left });
        r.f.win.dispatch_event(WindowEvent::PointerMoved { position: at(x + 40.0) });
        r.f.win.dispatch_event(WindowEvent::PointerReleased { position: at(x + 40.0), button: PointerEventButton::Left });
        r.f.shot();
        let (x, y) = r.slider_pos(i, 0.7);
        r.double_click(x, y);
        let p = r.f.ui.invoke_ed_adj_value_at(i as i32);
        r.double_click(p.x, p.y);
    }
    // the resets
    assert!(!r.f.ui.get_ed_adj_reset_all_enabled(), "Reset all is locked too, although there is something to reset");
    assert!(!r.f.ui.get_ed_adj_light_reset_enabled() && !r.f.ui.get_ed_adj_detail_reset_enabled());
    r.click_button(|ui| ui.get_ed_adj_reset_all_at());
    r.click_button(|ui| ui.get_ed_adj_light_reset_at());
    r.click_button(|ui| ui.get_ed_adj_detail_reset_at());
    assert!(r.log().is_empty(), "something reached the session while exporting: {:?}", r.log());
    assert_eq!(r.adj_all(), before);
    assert_eq!(r.f.ui.get_adjust().exposure, 40);
    // the editor's other controls still work while exporting (only the sliders are locked)
    // and unlocking brings everything back
    r.f.ui.set_exporting(false);
    r.f.shot();
    assert!(r.f.ui.get_ed_adj_reset_all_enabled());
    r.click_slider(EXPOSURE, 1.0);
    assert_eq!((r.take_log(), r.adj("exposure")), (vec!["adjust-changed".to_string()], 100));
}

#[test]
fn keyboard_steps() {
    let r = clip_rig();
    r.click_slider(HIGHLIGHTS, 0.5); // focus; it is at 0 already
    assert!(r.f.ui.invoke_ed_adj_row_focused(HIGHLIGHTS as i32));
    assert!(r.take_log().is_empty());
    let step = |k: Key, want: i32| {
        r.press(k);
        assert_eq!(r.adj("highlights"), want);
        assert_eq!(r.f.ui.invoke_ed_adj_row_value_text(HIGHLIGHTS as i32).as_str(), if want > 0 { format!("+{want}") } else { want.to_string() });
    };
    step(Key::RightArrow, 1);
    step(Key::RightArrow, 2);
    step(Key::LeftArrow, 1);
    step(Key::UpArrow, 2);
    step(Key::DownArrow, 1);
    r.shift(true);
    step(Key::RightArrow, 11);
    step(Key::RightArrow, 21);
    step(Key::LeftArrow, 11);
    step(Key::DownArrow, 1);
    step(Key::LeftArrow, -9);
    r.shift(false);
    step(Key::LeftArrow, -10);
    step(Key::Home, -100);
    step(Key::End, 100);
    r.shift(true);
    step(Key::LeftArrow, 90);
    r.shift(false);
    assert_eq!(r.take_log().len(), 14, "one adjust-changed per key");
    // `0` resets (one reset-adjust); at 0 already it does nothing
    r.press("0");
    assert_eq!((r.take_log(), r.adj("highlights")), (vec!["reset highlights".to_string()], 0));
    r.press("0");
    r.press("x");
    r.press(Key::Return);
    assert!(r.take_log().is_empty());
    // a 0..100 slider: arrows from the minimum, Shift from near the top
    r.click_slider(SHARPNESS, 0.0);
    r.take_log();
    r.press(Key::LeftArrow);
    assert_eq!((r.adj("sharpness"), r.take_log().len()), (0, 0));
    r.press(Key::RightArrow);
    assert_eq!(r.adj("sharpness"), 1);
    r.shift(true);
    r.press(Key::RightArrow);
    r.shift(false);
    assert_eq!(r.adj("sharpness"), 11);
    assert_eq!(r.f.ui.invoke_ed_adj_row_value_text(SHARPNESS as i32).as_str(), "11", "no plus sign on a 0..100 slider");
    r.press(Key::End);
    r.shift(true);
    r.press(Key::RightArrow);
    r.shift(false);
    assert_eq!(r.adj("sharpness"), 100);
    // the keys go to the focused slider only
    assert_eq!(r.adj("highlights"), 0);
    r.take_log();
}

#[test]
fn panel_scrolls_and_nothing_clips_at_720x520_and_640x480() {
    for (w, h) in [(720, 520), (640, 480)] {
        let r = Rig::new(true, w, h, &[("C:/v/a.mp4", 10.0)]);
        r.f.shot();
        let ui = &r.f.ui;
        let (top, bottom, right) = (ui.get_ed_adj_view_top(), ui.get_ed_adj_view_bottom(), ui.get_ed_adj_view_right());
        let (content, visible) = (ui.get_ed_adj_content_height(), bottom - top);
        assert!(content > visible + 100.0, "{w}x{h}: {content} px of controls in {visible} px: the column must scroll");
        assert!(right <= w as f32 && bottom <= h as f32, "{w}x{h}: the column ends inside the window");
        // not wider than the column, whatever the row
        for i in 0..14 {
            let (tl, br) = (ui.invoke_ed_adj_row_tl(i), ui.invoke_ed_adj_row_br(i));
            assert!(tl.x >= 0.0 && br.x <= right + 0.5 && br.x - tl.x > 100.0, "{w}x{h}: row {i} spans {}..{} in a column ending at {right}", tl.x, br.x);
        }
        // the first row is inside at the start
        let tl = ui.invoke_ed_adj_row_tl(0);
        assert!(tl.y >= top && ui.invoke_ed_adj_row_br(0).y <= bottom, "{w}x{h}: first row inside");
        // every row can be scrolled into view and used there
        for i in 0..14 {
            r.reveal(i);
            let ui = &r.f.ui;
            let (tl, br) = (ui.invoke_ed_adj_row_tl(i as i32), ui.invoke_ed_adj_row_br(i as i32));
            assert!(tl.y >= top - 0.5 && br.y <= bottom + 0.5, "{w}x{h}: row {i} at {}..{} outside {top}..{bottom}", tl.y, br.y);
            r.click_slider(i, 1.0);
            assert_eq!(r.adj(ADJ_FIELDS[i].0), ADJ_FIELDS[i].3, "{w}x{h}: row {i} cannot be used where it was scrolled to");
        }
        // the end of the content can be reached: the last row, and the cards below it
        r.scroll_to_end();
        let ui = &r.f.ui;
        assert!((ui.get_ed_adj_scroll_y() + (content - visible)).abs() < 1.0, "{w}x{h}: scrolled to {} of {}", ui.get_ed_adj_scroll_y(), content - visible);
        assert!(ui.invoke_ed_adj_row_br(13).y <= bottom && ui.get_ed_adj_card_br().y <= bottom + 0.5, "{w}x{h}: the panel's end is reachable");
        // and back
        ui.set_ed_adj_scroll_y(0.0);
        r.f.shot();
        assert!(r.f.ui.invoke_ed_adj_row_tl(0).y >= top);
    }
}

#[test]
fn sections_fold_and_unfold() {
    let r = clip_rig();
    r.f.shot();
    let full = r.f.ui.get_ed_adj_content_height();
    r.click_slider(EXPOSURE, 0.6); // focus it (exposure 20)
    r.take_log();
    assert_eq!(r.adj("exposure"), 20);
    // fold Light: the content shrinks by its rows, no callback, the session is untouched
    r.click_button(|ui| ui.get_ed_adj_light_toggle_at());
    let folded = r.f.ui.get_ed_adj_content_height();
    assert!(full - folded > 6.0 * 36.0, "{full} -> {folded}");
    assert!(r.take_log().is_empty());
    assert_eq!(r.adj("exposure"), 20);
    // a slider that had the focus when its section folded does not answer keys any more
    r.press(Key::RightArrow);
    r.press("0");
    assert_eq!(r.adj("exposure"), 20);
    assert!(r.take_log().is_empty(), "{:?}", r.log());
    // its values survive and its reset works folded
    r.click_button(|ui| ui.get_ed_adj_light_reset_at());
    assert_eq!((r.take_log(), r.adj("exposure")), (vec!["reset light".to_string()], 0));
    // the other sections fold independently; the header unfolds too
    r.click_button(|ui| ui.get_ed_adj_color_toggle_at());
    let both = r.f.ui.get_ed_adj_content_height();
    assert!(both < folded - 4.0 * 36.0, "{full} -> {folded} -> {both}");
    r.click_button(|ui| ui.get_ed_adj_light_toggle_at());
    r.click_button(|ui| ui.get_ed_adj_color_toggle_at());
    assert!((r.f.ui.get_ed_adj_content_height() - full).abs() < 0.5, "unfolded again");
    assert!(r.take_log().is_empty());
}

#[test]
fn render_adjust_panel_light_dark() {
    for (name, light) in [("light", true), ("dark", false)] {
        for (w, h, suffix) in [(W, H, ""), (640, 480, "-640x480")] {
            let r = Rig::new(light, w, h, &[("C:/Videos/2026-10-24 03-31-12.mp4", 12.5)]);
            for (field, v) in [("exposure", 35), ("contrast", -20), ("brightness", 10), ("highlights", -60), ("saturation", 40), ("warmth", -30), ("sharpness", 25), ("vignette", 60)] {
                r.put(field, v);
            }
            let top = r.f.shot();
            assert_eq!(r.f.ui.get_ed_adj_scroll_y(), 0.0);
            top.save_png(&format!("editor-adjust{suffix}-{name}"));
            // scrolled to the end: the last rows and the cards below them
            r.scroll_to_end();
            let end = r.f.shot();
            end.save_png(&format!("editor-adjust-end{suffix}-{name}"));
            assert!(luma_mean(&top) != luma_mean(&end), "scrolling changed nothing");
        }
    }
}

// ---- fix round 1 ----

fn section_flag(ui: &App, s: adjust_ui::Section) -> bool {
    match s {
        adjust_ui::Section::Light => ui.get_ed_adj_light_reset_enabled(),
        adjust_ui::Section::Color => ui.get_ed_adj_color_reset_enabled(),
        adjust_ui::Section::Detail => ui.get_ed_adj_detail_reset_enabled(),
    }
}

#[test]
fn every_reset_target_reaches_the_session_by_its_exact_name() {
    let r = clip_rig();
    for (i, (name, _, min, max, _)) in ADJ_FIELDS.iter().enumerate() {
        let thumb = (30 - min) as f32 / (max - min) as f32; // where the thumb sits at 30
        // double click on the number
        r.put(name, 30);
        r.take_log();
        r.reveal(i);
        let p = r.f.ui.invoke_ed_adj_value_at(i as i32);
        r.double_click(p.x, p.y);
        assert_eq!((r.take_log(), r.adj(name)), (vec![format!("reset {name}")], 0), "number of {name}");
        // double click on the slider's thumb: a grab, so no change comes before the reset
        r.put(name, 30);
        r.take_log();
        let (x, y) = r.slider_pos(i, thumb);
        r.double_click(x + 6.0, y); // on the thumb but off its centre: a jump would change the value
        assert_eq!((r.take_log(), r.adj(name)), (vec![format!("reset {name}")], 0), "thumb of {name}");
        // the `0` key on the focused slider
        r.put(name, 30);
        r.take_log();
        r.press("0");
        assert_eq!((r.take_log(), r.adj(name)), (vec![format!("reset {name}")], 0), "key of {name}");
    }
}

#[test]
fn a_press_on_the_thumb_grabs_it_and_a_press_on_the_track_jumps() {
    let r = clip_rig();
    r.put("exposure", 40); // the thumb is at 0.7 of the range
    r.take_log();
    // a click on the thumb changes nothing; a double click only resets
    let (x, y) = r.slider_pos(EXPOSURE, 0.7);
    let (x, y) = (x + 6.0, y); // on the thumb (8 px radius) but off its centre: a jump would change the value
    click(&r.f.win, x, y);
    r.f.shot();
    assert!(r.take_log().is_empty(), "a click on the thumb moved it");
    r.double_click(x, y);
    assert_eq!((r.take_log(), r.adj("exposure")), (vec!["reset exposure".to_string()], 0));
    // a drag that starts on the thumb moves it
    r.put("exposure", 40);
    r.take_log();
    let (x, y) = r.slider_pos(EXPOSURE, 0.7);
    let x = x + 6.0;
    let at = |x: f32| slint::LogicalPosition::new(x, y);
    r.f.win.dispatch_event(WindowEvent::PointerMoved { position: at(x) });
    r.f.win.dispatch_event(WindowEvent::PointerPressed { position: at(x), button: PointerEventButton::Left });
    assert!(r.take_log().is_empty(), "the press on the thumb");
    let (x2, _) = r.slider_pos(EXPOSURE, 0.9);
    r.f.win.dispatch_event(WindowEvent::PointerMoved { position: at(x2) });
    r.f.win.dispatch_event(WindowEvent::PointerReleased { position: at(x2), button: PointerEventButton::Left });
    r.f.shot();
    assert_eq!(r.adj("exposure"), 80);
    assert!(!r.take_log().is_empty());
    // a click on the bare track still jumps there
    r.click_slider(EXPOSURE, 0.2);
    assert_eq!(r.adj("exposure"), -60);
    assert_eq!(r.take_log().last().map(String::as_str), Some("adjust-changed"));
}

#[test]
fn tab_focus_scrolls_the_row_into_view_and_a_visible_row_does_not_move_the_scroll() {
    for (w, h) in [(720, 520), (640, 480)] {
        let r = Rig::new(true, w, h, &[("C:/v/a.mp4", 10.0)]);
        let inside = |r: &Rig, i: i32| {
            let ui = &r.f.ui;
            let (tl, br) = (ui.invoke_ed_adj_row_tl(i), ui.invoke_ed_adj_row_br(i));
            tl.y >= ui.get_ed_adj_view_top() - 0.5 && br.y <= ui.get_ed_adj_view_bottom() + 0.5
        };
        let focused = |r: &Rig| (0..14).find(|i| r.f.ui.invoke_ed_adj_row_focused(*i));
        let tab = |r: &Rig, k: Key| {
            r.press(k);
            r.f.shot(); // the focus change is handled one turn later
        };
        // rows that are in view: Tab from row 0 to rows 1..3 does not move the scroll
        r.click_slider(0, 0.5);
        let mut kept = 0;
        for want in 1..=3 {
            let was_in_view = inside(&r, want);
            let scroll = r.f.ui.get_ed_adj_scroll_y();
            tab(&r, Key::Tab);
            assert_eq!(focused(&r), Some(want), "{w}x{h}");
            if was_in_view {
                kept += 1;
                assert_eq!(r.f.ui.get_ed_adj_scroll_y(), scroll, "{w}x{h}: row {want} was in view, the scroll moved");
            } else {
                assert!(inside(&r, want), "{w}x{h}: row {want} was not brought into view");
            }
        }
        assert!(kept >= 1, "{w}x{h}: no row was in view, the test proves nothing");
        // Tab through the whole panel: every row that gets the focus is completely in view
        let mut seen = Vec::new();
        for _ in 0..40 {
            tab(&r, Key::Tab);
            if let Some(i) = focused(&r) {
                assert!(inside(&r, i), "{w}x{h}: focused row {i} is outside the view after Tab");
                seen.push(i);
            }
        }
        assert!((0..14).all(|i| seen.contains(&i)), "{w}x{h}: Tab reached rows {seen:?}");
        // and backwards (Shift+Tab)
        let mut back = Vec::new();
        for _ in 0..40 {
            tab(&r, Key::Backtab);
            if let Some(i) = focused(&r) {
                assert!(inside(&r, i), "{w}x{h}: focused row {i} is outside the view after Shift+Tab");
                back.push(i);
            }
        }
        assert!((0..14).all(|i| back.contains(&i)), "{w}x{h}: Shift+Tab reached rows {back:?}");
        // a pointer press on a row never moves the scroll under the pointer
        r.f.ui.set_ed_adj_scroll_y(0.0);
        r.f.shot();
        let (x, y) = r.slider_pos(0, 0.5);
        let at = r.f.ui.get_ed_adj_scroll_y();
        click(&r.f.win, x, y);
        r.f.shot();
        assert_eq!(r.f.ui.get_ed_adj_scroll_y(), at, "{w}x{h}");
    }
}

#[test]
fn each_row_belongs_to_its_section_shows_its_label_and_is_bound_to_its_own_field() {
    use adjust_ui::Section;
    let r = clip_rig();
    for (i, (name, label, _, _, section)) in ADJ_FIELDS.iter().enumerate() {
        assert_eq!(r.f.ui.invoke_ed_adj_row_label(i as i32).as_str(), *label, "label of row {i}");
        r.put(name, 1);
        for s in [Section::Light, Section::Color, Section::Detail] {
            assert_eq!(section_flag(&r.f.ui, s), s == *section, "{name}: reset button of {s:?}");
        }
        for j in 0..14 {
            let want = if j == i {
                if ADJ_FIELDS[j].2 < 0 {
                    "+1"
                } else {
                    "1"
                }
            } else {
                "0"
            };
            assert_eq!(r.f.ui.invoke_ed_adj_row_value_text(j as i32).as_str(), want, "{name} shows in row {j}");
        }
        r.put(name, 0);
    }
}

#[test]
fn the_mouse_wheel_over_a_slider_scrolls_the_column_and_never_changes_a_value() {
    let r = clip_rig();
    r.put("exposure", 40);
    r.click_slider(HIGHLIGHTS, 0.5); // a focused slider
    r.take_log();
    r.f.ui.set_ed_adj_scroll_y(0.0);
    r.f.shot();
    let at = r.f.ui.invoke_ed_adj_slider_at(EXPOSURE as i32, 0.3);
    let p = slint::LogicalPosition::new(at.x, at.y);
    r.f.win.dispatch_event(WindowEvent::PointerMoved { position: p });
    r.f.win.dispatch_event(WindowEvent::PointerScrolled { position: p, delta_x: 0.0, delta_y: -60.0 });
    r.f.shot();
    assert!(r.f.ui.get_ed_adj_scroll_y() < 0.0, "the wheel did not scroll the column");
    assert_eq!(r.adj("exposure"), 40);
    assert!(r.take_log().is_empty(), "{:?}", r.log());
    // and back up (over the slider's new place)
    let at = r.f.ui.invoke_ed_adj_slider_at(HIGHLIGHTS as i32, 0.3);
    let p = slint::LogicalPosition::new(at.x, at.y);
    r.f.win.dispatch_event(WindowEvent::PointerMoved { position: p });
    r.f.win.dispatch_event(WindowEvent::PointerScrolled { position: p, delta_x: 0.0, delta_y: 600.0 });
    r.f.shot();
    assert_eq!(r.f.ui.get_ed_adj_scroll_y(), 0.0);
    assert_eq!((r.adj("exposure"), r.adj("highlights")), (40, 0));
    assert!(r.log().is_empty());
}

// ---- Output and Subtitles panels (Task 6) ----
// Control numbers of the page hooks: Output card 0..4, Subtitles card 5..9.
const FPS: usize = 0;
const SMOOTH: usize = 1;
const RES: usize = 2;
const CODEC: usize = 3;
const QUALITY: usize = 4;
const MODE: usize = 5;
const LANG: usize = 6;
const MODEL: usize = 7;
const DOWNLOAD: usize = 8;
const CANCEL: usize = 9;

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("ui_editor_models_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    assert!(std::fs::create_dir_all(&d).is_ok());
    d
}

/// A file of `len` bytes (zero filled; nothing reads it).
fn file_of(dir: &std::path::Path, name: &str, len: u64) {
    let f = std::fs::File::create(dir.join(name)).unwrap_or_else(|e| panic!("{e}"));
    f.set_len(len).unwrap_or_else(|e| panic!("{e}"));
}

impl Rig {
    fn ctl_box(&self, i: usize) -> (Pt, Pt) {
        (self.f.ui.invoke_ed_out_ctl_tl(i as i32), self.f.ui.invoke_ed_out_ctl_br(i as i32))
    }
    fn ctl_centre(ui: &App, i: usize) -> Pt {
        let (tl, br) = (ui.invoke_ed_out_ctl_tl(i as i32), ui.invoke_ed_out_ctl_br(i as i32));
        Pt { x: (tl.x + br.x) / 2.0, y: (tl.y + br.y) / 2.0 }
    }
    fn ctl_enabled(&self, i: usize) -> bool {
        self.f.ui.invoke_ed_out_ctl_enabled(i as i32)
    }
    fn ctl_focused(&self) -> Option<usize> {
        (0..10).find(|i| self.f.ui.invoke_ed_out_ctl_focused(*i as i32))
    }
    /// Scrolls control `i` into the column and clicks its centre.
    fn click_ctl(&self, i: usize) {
        let (x, y) = self.bring(|ui| Rig::ctl_centre(ui, i));
        click(&self.f.win, x, y);
        self.f.shot();
    }
    /// Opens the Select `i` (currently at row `cur` of `n`) and picks row `to` with the keys.
    fn pick(&self, i: usize, cur: i32, to: i32, n: i32) {
        self.click_ctl(i);
        for _ in 0..(to - cur).rem_euclid(n) {
            self.press(Key::DownArrow);
        }
        self.press("\n");
    }
    /// Changes what the glue keeps about the models and pushes the page again.
    fn models(&self, f: impl FnOnce(&mut Models)) {
        MODELS.with(|m| f(&mut m.borrow_mut()));
        push_output(&self.f.ui, &self.session.borrow());
        self.f.shot();
    }
    fn tab(&self, k: Key) {
        self.press(k);
        self.f.shot(); // the focus change is handled one turn later
    }
    /// Keyboard focus on control `i`: from the last slider, Tab until it has it.
    fn focus_ctl(&self, i: usize) {
        self.click_slider(13, 0.5);
        for _ in 0..40 {
            if self.ctl_focused() == Some(i) {
                return;
            }
            self.tab(Key::Tab);
        }
        panic!("Tab never reached control {i}");
    }
    fn inside_column(&self, i: usize) -> bool {
        let ui = &self.f.ui;
        let (tl, br) = self.ctl_box(i);
        tl.y >= ui.get_ed_adj_view_top() - 0.5 && br.y <= ui.get_ed_adj_view_bottom() + 0.5 && tl.x >= 0.0 && br.x <= ui.get_ed_adj_view_right() + 0.5
    }
}

#[test]
fn fps_smooth_switch_only_with_fps() {
    let r = clip_rig();
    assert!(!r.ctl_enabled(SMOOTH), "smooth needs a frame rate");
    r.click_ctl(SMOOTH);
    assert!(r.log().is_empty() && !r.session.borrow().smooth_fps && !r.f.ui.get_out_smooth());
    r.pick(FPS, 0, 2, 5); // 30
    assert_eq!((r.take_log(), r.session.borrow().fps), (vec!["output-changed".to_string()], Some(30)));
    assert!(r.ctl_enabled(SMOOTH));
    r.click_ctl(SMOOTH);
    assert_eq!((r.take_log(), r.session.borrow().smooth_fps, r.f.ui.get_out_smooth()), (vec!["output-changed".to_string()], true, true));
    // the words next to the switch toggle it too
    let (tl, br) = r.ctl_box(SMOOTH);
    click(&r.f.win, br.x + 20.0, (tl.y + br.y) / 2.0);
    r.f.shot();
    assert_eq!((r.take_log(), r.session.borrow().smooth_fps), (vec!["output-changed".to_string()], false));
    click(&r.f.win, br.x + 20.0, (tl.y + br.y) / 2.0);
    r.f.shot();
    assert!(r.session.borrow().smooth_fps);
    r.take_log();
    // Keep: smooth goes off in the session and on the page, the switch is dead again and nothing is remembered
    r.pick(FPS, 2, 0, 5);
    assert_eq!((r.session.borrow().fps, r.session.borrow().smooth_fps, r.f.ui.get_out_smooth()), (None, false, false));
    assert!(!r.ctl_enabled(SMOOTH));
    r.take_log();
    r.pick(FPS, 0, 3, 5); // 60 again: still off
    assert_eq!((r.session.borrow().fps, r.session.borrow().smooth_fps, r.f.ui.get_out_smooth()), (Some(60), false, false));
    // every frame rate row
    for (to, fps) in [(1, 24), (2, 30), (3, 60), (4, 120)] {
        let cur = r.f.ui.get_out_fps_index();
        r.pick(FPS, cur, to, 5);
        assert_eq!(r.session.borrow().fps, Some(fps), "row {to}");
    }
}

#[test]
fn resolution_options_map_to_heights_and_upscale_label() {
    let r = clip_rig(); // 1280x720
    r.f.shot();
    assert_eq!(r.f.ui.get_ed_out_upscale_height(), 0.0, "Keep: no label");
    let mut cur = 0;
    // 2160p, 1440p, 1080p are above the clip's 720; 720p and 480p are not
    for (to, height, upscale) in [(1, 2160, true), (2, 1440, true), (3, 1080, true), (4, 720, false), (5, 480, false), (0, 0, false)] {
        r.pick(RES, cur, to, 6);
        cur = to;
        let want = if height == 0 { None } else { Some(height) };
        assert_eq!(r.session.borrow().scale_height, want, "row {to}");
        assert_eq!(r.f.ui.get_ed_out_upscale_height() > 0.0, upscale, "row {to}: label for {height}p");
        assert_eq!(r.f.ui.get_out_upscale(), upscale);
    }
    assert_eq!(r.f.ui.get_ed_out_upscale_text().as_str(), "Upscaling");
    assert_eq!(r.take_log(), vec!["output-changed"; 6]);
    // the label follows the FIRST clip: a bigger clip in front makes 1080p a plain downscale
    let big = clip_rig();
    {
        let mut first = info(10.0);
        first.width = 1920;
        first.height = 1080;
        *big.session.borrow_mut() = Session::open("C:/v/big.mp4".into(), first).unwrap_or_else(|e| panic!("{e}"));
    }
    big.pick(RES, 0, 3, 6); // 1080p
    assert_eq!((big.session.borrow().scale_height, big.f.ui.get_ed_out_upscale_height()), (Some(1080), 0.0));
    big.pick(RES, 3, 2, 6); // 1440p
    assert!(big.f.ui.get_ed_out_upscale_height() > 0.0);
}

#[test]
fn estimate_line_matches_session() {
    let r = clip_rig();
    r.f.shot();
    let same = |r: &Rig| {
        let want = output_ui::estimate_line(&r.session.borrow());
        assert_eq!(r.f.ui.get_ed_out_estimate_text().as_str(), want);
        assert!(r.f.ui.get_ed_out_estimate_height() > 0.0);
        want
    };
    assert_eq!(same(&r), "Estimated output: 1280\u{d7}720, 30 fps, 0:10.0");
    r.pick(FPS, 0, 3, 5); // 60 fps
    assert_eq!(same(&r), "Estimated output: 1280\u{d7}720, 60 fps, 0:10.0");
    r.pick(RES, 0, 5, 6); // 480p
    assert_eq!(same(&r), "Estimated output: 852\u{d7}480, 60 fps, 0:10.0");
    r.pick(RES, 5, 1, 6); // 2160p: enlarged
    assert_eq!(same(&r), "Estimated output: 3840\u{d7}2160, 60 fps, 0:10.0");
    // a cut changes the length; the next refresh shows it
    {
        let mut s = r.session.borrow_mut();
        s.set_playhead(4.0);
        assert_eq!(s.split_at_playhead(), Ok(()));
        assert_eq!(s.remove_segment(0), Ok(()));
    }
    r.pick(CODEC, 0, 1, 2);
    assert_eq!(same(&r), "Estimated output: 3840\u{d7}2160, 60 fps, 0:06.0");
    // a second clip adds its length; the size still follows the first
    assert_eq!(r.session.borrow_mut().add_clip("C:/v/b.mp4".into(), info(5.0)), Ok(()));
    r.pick(QUALITY, 1, 2, 3);
    assert_eq!(same(&r), "Estimated output: 3840\u{d7}2160, 60 fps, 0:11.0");
}

#[test]
fn model_status_reflects_files_on_disk() {
    let r = clip_rig();
    let dir = temp_dir("status");
    r.models(|m| m.dir = dir.clone());
    let status = |r: &Rig| r.f.ui.get_ed_sub_status_text().to_string();
    assert_eq!((status(&r).as_str(), r.f.ui.get_sub_model_present()), ("Not downloaded", false));
    assert!(r.ctl_enabled(DOWNLOAD));
    // a cut-off file is not the model
    file_of(&dir, "ggml-tiny.en.bin", 1000);
    r.models(|_| {});
    assert_eq!(status(&r), "Not downloaded");
    file_of(&dir, "ggml-tiny.en.bin", 77_704_715);
    r.models(|_| {});
    assert_eq!((status(&r).as_str(), r.f.ui.get_sub_model_present()), ("Ready (74 MiB)", true));
    assert!(!r.ctl_enabled(DOWNLOAD), "nothing to download");
    // the other model is judged by its own file: switching the Select refreshes the line
    r.pick(MODEL, 0, 1, 5);
    assert_eq!(r.session.borrow().sub_model, recorder::editor::subtitles::ModelChoice::BaseEn);
    assert_eq!((status(&r).as_str(), r.f.ui.get_sub_model_present()), ("Not downloaded", false));
    assert!(r.ctl_enabled(DOWNLOAD));
    file_of(&dir, "ggml-base.en.bin", 147_964_211);
    r.models(|_| {});
    assert_eq!(status(&r), "Ready (141 MiB)");
    r.pick(MODEL, 1, 0, 5);
    assert_eq!(status(&r), "Ready (74 MiB)");
    // a failed download shows its error until the model is there
    std::fs::remove_file(dir.join("ggml-tiny.en.bin")).unwrap_or_else(|e| panic!("{e}"));
    r.models(|m| m.error = Some("download incomplete".into()));
    assert_eq!(status(&r), "Download failed: download incomplete");
    assert!(r.ctl_enabled(DOWNLOAD), "a retry is possible");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn download_button_disabled_when_present_and_cancel_works() {
    let r = clip_rig();
    let dir = temp_dir("download");
    r.models(|m| m.dir = dir.clone());
    // missing: Download works, Cancel is not there
    assert!(r.ctl_enabled(DOWNLOAD) && !r.ctl_enabled(CANCEL));
    r.click_ctl(DOWNLOAD);
    assert_eq!(r.take_log(), vec!["download-model"]);
    // running (the owner says so): Download is dead, Cancel is live and inside the column
    r.models(|m| m.downloading = true);
    assert_eq!(r.f.ui.get_ed_sub_status_text().as_str(), "Downloading\u{2026}");
    assert!(r.f.ui.get_sub_downloading() && !r.ctl_enabled(DOWNLOAD) && r.ctl_enabled(CANCEL));
    r.click_ctl(DOWNLOAD);
    assert!(r.log().is_empty(), "a second download was asked for");
    r.click_ctl(CANCEL);
    assert_eq!(r.take_log(), vec!["cancel-download"]);
    assert!(r.inside_column(CANCEL) && r.inside_column(DOWNLOAD));
    // the owner stops it (what the glue does once the worker is gone): back to "Not downloaded", Cancel gone
    r.models(|m| m.downloading = false);
    assert_eq!(r.f.ui.get_ed_sub_status_text().as_str(), "Not downloaded");
    assert!(r.ctl_enabled(DOWNLOAD) && !r.ctl_enabled(CANCEL));
    // present: Download is disabled and a click does nothing
    file_of(&dir, "ggml-tiny.en.bin", 77_704_715);
    r.models(|_| {});
    assert!(!r.ctl_enabled(DOWNLOAD));
    r.click_ctl(DOWNLOAD);
    assert!(r.log().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn subtitle_mode_requires_model_message() {
    let r = clip_rig();
    let dir = temp_dir("message");
    r.models(|m| m.dir = dir.clone());
    r.f.shot();
    assert_eq!(r.f.ui.get_ed_sub_warning_height(), 0.0, "mode Off: nothing to say");
    // every mode but Off asks for the model
    for (to, cur) in [(1, 0), (2, 1), (3, 2)] {
        r.pick(MODE, cur, to, 4);
        assert_eq!(r.f.ui.get_ed_sub_warning_text().as_str(), "Download the tiny.en model to make subtitles", "mode {to}");
        assert!(r.f.ui.get_ed_sub_warning_height() > 0.0);
    }
    assert_eq!(r.session.borrow().subtitles_after_export, Some(recorder::editor::session::SubtitleChoice::Burn));
    // the message names the chosen model
    r.pick(MODEL, 0, 1, 5);
    assert_eq!(r.f.ui.get_ed_sub_warning_text().as_str(), "Download the base.en model to make subtitles");
    // with the model on disk there is nothing to say
    file_of(&dir, "ggml-base.en.bin", 147_964_211);
    r.models(|_| {});
    assert_eq!(r.f.ui.get_ed_sub_warning_height(), 0.0);
    r.pick(MODEL, 1, 0, 5); // tiny.en is not there
    assert!(r.f.ui.get_ed_sub_warning_height() > 0.0);
    r.pick(MODE, 3, 0, 4); // Off again
    assert_eq!(r.f.ui.get_ed_sub_warning_height(), 0.0);
    // language rows reach the session as codes the transcriber accepts (a multilingual model unlocks the row)
    r.pick(MODEL, 0, 3, 5);
    let mut cur = 0;
    for to in 0..9 {
        r.pick(LANG, cur, to, 9);
        cur = to;
        let code = r.session.borrow().sub_language.clone();
        assert_eq!(code, output_ui::LANGUAGES[to as usize]);
        assert!(recorder::editor::subtitles::valid_language(&code));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A rig with 30 fps chosen, so every control of the Output card is live.
fn live_rig() -> Rig {
    let r = clip_rig();
    r.pick(FPS, 0, 2, 5);
    r.take_log();
    r
}

#[test]
fn controls_locked_while_exporting() {
    let closed = live_rig();
    closed.f.ui.set_exporting(true);
    hover(&closed.f.win, 1.0, 1.0);
    let baseline = closed.f.shot();
    let r = live_rig();
    let before = output_ui::view_of(&r.session.borrow());
    for use_enter in [false, true] {
        r.f.ui.set_exporting(false);
        r.f.shot();
        let unlocked = r.f.shot();
        r.click_ctl(FPS);
        assert_ne!(r.f.shot().rgba, unlocked.rgba, "the list did not open");
        r.f.ui.set_exporting(true); // the export starts while the list is open
        r.f.shot();
        if use_enter {
            r.press(Key::DownArrow);
            r.press("\n");
        } else {
            let p = Rig::ctl_centre(&r.f.ui, FPS);
            click(&r.f.win, p.x, p.y + 41.0 + 30.0 * 3.0);
        }
        hover(&r.f.win, 1.0, 1.0);
        let shot = r.f.shot();
        assert_eq!(r.session.borrow().fps, Some(30), "a locked list changed the frame rate (enter: {use_enter})");
        assert!(r.log().is_empty(), "{:?} (enter: {use_enter})", r.log());
        assert!(shot.rgba == baseline.rgba, "the list is still open after the lock (enter: {use_enter})");
    }
    // every control is dead: the flags, the pointer, and the keys on a control that had the focus
    for i in 0..10 {
        assert!(!r.ctl_enabled(i), "control {i} is enabled while exporting");
    }
    r.models(|m| m.downloading = true);
    for i in [FPS, SMOOTH, RES, CODEC, QUALITY, MODE, LANG, MODEL, DOWNLOAD, CANCEL] {
        r.click_ctl(i);
        r.press(Key::DownArrow);
        r.press("\n");
        r.press(" ");
        hover(&r.f.win, 1.0, 1.0);
    }
    let (tl, br) = r.ctl_box(SMOOTH);
    click(&r.f.win, br.x + 20.0, (tl.y + br.y) / 2.0); // the words next to the switch
    r.f.shot();
    assert!(r.log().is_empty(), "something reached the session while exporting: {:?}", r.log());
    assert_eq!(output_ui::view_of(&r.session.borrow()), before, "the session changed");
    // keyboard focus that was on a control when the lock started
    r.f.ui.set_exporting(false);
    r.models(|m| m.downloading = false);
    for i in [FPS, SMOOTH] {
        r.focus_ctl(i);
        r.take_log(); // the click on the slider on the way
        r.f.ui.set_exporting(true);
        hover(&r.f.win, 1.0, 1.0);
        let locked = r.f.shot();
        for k in ["\n", " "] {
            r.press(k);
        }
        r.press(Key::DownArrow);
        hover(&r.f.win, 1.0, 1.0);
        assert!(r.f.shot().rgba == locked.rgba, "control {i}: a key opened or changed something while exporting");
        assert!(r.log().is_empty(), "control {i}: {:?}", r.log());
        r.f.ui.set_exporting(false);
        r.f.shot();
    }
    // unlocked again: everything answers
    r.pick(RES, 0, 4, 6);
    r.click_ctl(DOWNLOAD);
    assert_eq!(r.take_log(), vec!["output-changed", "download-model"]);
    assert_eq!(r.session.borrow().scale_height, Some(720));
}

#[test]
fn panels_stay_inside_the_scroll_area_and_are_reachable_by_tab() {
    for (w, h) in [(720, 520), (640, 480)] {
        let r = Rig::new(true, w, h, &[("C:/v/a.mp4", 10.0)]);
        r.pick(FPS, 0, 2, 5); // a frame rate, so the switch can take the focus
        r.f.shot();
        let ui = &r.f.ui;
        let (top, bottom, right) = (ui.get_ed_adj_view_top(), ui.get_ed_adj_view_bottom(), ui.get_ed_adj_view_right());
        assert!(ui.get_ed_adj_content_height() > bottom - top + 100.0, "{w}x{h}: the column must scroll");
        // the controls are narrower than the column
        for i in 0..9 {
            let (tl, br) = r.ctl_box(i);
            assert!(tl.x >= 0.0 && br.x <= right + 0.5 && br.x - tl.x > 20.0, "{w}x{h}: control {i} spans {}..{} in a column ending at {right}", tl.x, br.x);
        }
        // Tab from the last slider: every control gets the focus once, completely in view (a multilingual model,
        // so the language row is enabled)
        r.session.borrow_mut().sub_model = recorder::editor::subtitles::ModelChoice::Small;
        r.models(|_| {});
        r.click_slider(13, 0.5);
        let mut seen = Vec::new();
        for _ in 0..60 {
            r.tab(Key::Tab);
            if let Some(i) = r.ctl_focused() {
                assert!(r.inside_column(i), "{w}x{h}: control {i} has the focus but is not completely in view");
                if !seen.contains(&i) {
                    seen.push(i);
                }
            }
        }
        assert!((0..=8).all(|i| seen.contains(&i)), "{w}x{h}: Tab reached {seen:?}");
        assert!(!seen.contains(&CANCEL), "{w}x{h}: Cancel takes no focus while nothing downloads");
        // backwards
        let mut back = Vec::new();
        for _ in 0..60 {
            r.tab(Key::Backtab);
            if let Some(i) = r.ctl_focused() {
                assert!(r.inside_column(i), "{w}x{h}: control {i} (Shift+Tab) is not completely in view");
                if !back.contains(&i) {
                    back.push(i);
                }
            }
        }
        assert!((0..=8).all(|i| back.contains(&i)), "{w}x{h}: Shift+Tab reached {back:?}");
        // while a download runs Cancel is reachable too, and Download (disabled) is not
        r.models(|m| m.downloading = true);
        r.click_slider(13, 0.5);
        let mut run = Vec::new();
        for _ in 0..60 {
            r.tab(Key::Tab);
            if let Some(i) = r.ctl_focused() {
                assert!(r.inside_column(i), "{w}x{h}: control {i} is not completely in view while downloading");
                run.push(i);
            }
        }
        assert!(run.contains(&CANCEL) && !run.contains(&DOWNLOAD), "{w}x{h}: Tab while downloading reached {run:?}");
        // the end of the column is the Subtitles card, and it can be scrolled into view completely
        r.scroll_to_end();
        let ui = &r.f.ui;
        assert!(ui.get_ed_sub_card_br().y <= ui.get_ed_adj_view_bottom() + 0.5, "{w}x{h}: the Subtitles card ends below the view");
        assert!(ui.get_ed_out_card_br().y < ui.get_ed_sub_card_br().y);
        assert!(ui.get_ed_sub_card_br().x <= right + 0.5 && ui.get_ed_out_card_br().x <= right + 0.5);
    }
}

#[test]
fn render_output_panel_light_dark() {
    for (name, light) in [("light", true), ("dark", false)] {
        for (w, h, suffix) in [(W, H, ""), (640, 480, "-640x480")] {
            let r = Rig::new(light, w, h, &[("C:/Videos/2026-10-24 03-31-12.mp4", 12.5)]);
            let dir = temp_dir(&format!("render_{name}{suffix}"));
            r.models(|m| m.dir = dir.clone());
            r.pick(FPS, 0, 3, 5); // 60 fps
            r.click_ctl(SMOOTH);
            r.pick(RES, 0, 3, 6); // 1080p: Upscaling
            r.pick(CODEC, 0, 1, 2);
            r.pick(QUALITY, 1, 2, 3);
            r.pick(MODE, 0, 2, 4); // embed
            r.pick(LANG, 0, 2, 9); // Vietnamese
            r.pick(MODEL, 0, 1, 5); // base.en: missing -> the warning
            // top of the Output card
            r.bring(|ui| ui.invoke_ed_out_ctl_tl(FPS as i32));
            r.f.ui.set_ed_adj_scroll_y((r.f.ui.get_ed_adj_scroll_y() + 40.0).min(0.0)); // the card's title too
            let out = r.f.shot();
            out.save_png(&format!("editor-output{suffix}-{name}"));
            // the end of the Output card: the Upscaling label, codec, quality and the estimate
            let ui = &r.f.ui;
            ui.set_ed_adj_scroll_y(ui.get_ed_adj_scroll_y() - (ui.get_ed_out_card_br().y - ui.get_ed_adj_view_bottom() + 6.0));
            r.f.shot().save_png(&format!("editor-output-end{suffix}-{name}"));
            // the Subtitles card, scrolled to the end
            r.scroll_to_end();
            let subs = r.f.shot();
            subs.save_png(&format!("editor-subtitles{suffix}-{name}"));
            assert!(luma_mean(&out) != luma_mean(&subs), "scrolling changed nothing");
            // a running download and a present model
            r.models(|m| m.downloading = true);
            r.f.shot().save_png(&format!("editor-subtitles-downloading{suffix}-{name}"));
            r.models(|m| m.downloading = false);
            file_of(&dir, "ggml-base.en.bin", 147_964_211);
            r.models(|_| {});
            r.f.shot().save_png(&format!("editor-subtitles-ready{suffix}-{name}"));
            // the longest list opens inside the window even at the bottom of the column
            r.scroll_to_end();
            r.click_ctl(LANG);
            r.f.shot().save_png(&format!("editor-subtitles-list{suffix}-{name}"));
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

// ---- the export bar (Task 7) ----

impl Rig {
    /// The export bar's state as the glue pushes it.
    fn bar(&self, exporting: bool, progress: f32, stage: &str, result: &str, warning: &str, failed: bool, reveal: bool) {
        let ui = &self.f.ui;
        ui.set_exporting(exporting);
        ui.set_export_progress(progress);
        ui.set_export_stage(stage.into());
        ui.set_export_result(result.into());
        ui.set_export_warning(warning.into());
        ui.set_export_failed(failed);
        ui.set_export_can_reveal(reveal);
        ui.set_export_cancelling(false);
        self.f.shot();
    }
}

#[test]
fn export_button_states_and_callbacks() {
    let r = Rig::new(true, W, H, &[("C:/v/a.mp4", 10.0)]);
    let f = &r.f;
    f.shot();
    // idle: Export answers, nothing else of the bar shows
    assert!(f.ui.get_ed_export_enabled());
    assert!(!f.ui.get_ed_export_progress_visible() && !f.ui.get_ed_export_cancel_visible() && !f.ui.get_ed_export_reveal_visible());
    f.click_at(f.ui.get_ed_export_at());
    assert_eq!(r.take_log(), ["start-export"]);
    // a recording runs: disabled, no click gets through, the tooltip says why
    f.ui.set_recording(true);
    f.shot();
    assert!(!f.ui.get_ed_export_enabled());
    f.click_at(f.ui.get_ed_export_at());
    assert!(r.log().is_empty(), "{:?}", r.log());
    let p = f.ui.get_ed_export_at();
    hover(&f.win, p.x, p.y);
    f.shot();
    assert_eq!(f.tip(), (true, "Locked while recording".to_string()));
    hover(&f.win, 1.0, 1.0);
    f.shot();
    f.ui.set_recording(false);
    f.shot();
    // the session cannot be exported: disabled, and no tooltip claiming a recording
    f.ui.set_export_blocked(true);
    f.shot();
    assert!(!f.ui.get_ed_export_enabled());
    f.click_at(f.ui.get_ed_export_at());
    hover(&f.win, p.x, p.y);
    f.shot();
    assert!(r.log().is_empty() && !f.tip().0, "{:?} {:?}", r.log(), f.tip());
    hover(&f.win, 1.0, 1.0);
    f.ui.set_export_blocked(false);
    f.shot();
    assert!(f.ui.get_ed_export_enabled());
    // no session: nothing to export
    f.ui.set_editor_open(false);
    f.shot();
    assert!(!f.ui.get_ed_export_enabled());
    f.ui.set_editor_open(true);
    // exporting: Export is off (also while a recording starts), the bar shows progress and Cancel
    r.bar(true, 0.42, "Exporting 42 %", "", "", false, false);
    assert!(!f.ui.get_ed_export_enabled());
    assert!(f.ui.get_ed_export_progress_visible() && f.ui.get_ed_export_cancel_visible() && !f.ui.get_ed_export_result_visible());
    assert_eq!(f.ui.get_ed_export_stage_text().as_str(), "Exporting 42 %");
    let (fill, track) = (f.ui.get_ed_export_progress_width(), f.ui.get_ed_export_progress_track());
    assert!(track > 100.0 && (fill / track - 0.42).abs() < 0.01, "fill {fill} of {track}");
    f.click_at(f.ui.get_ed_export_at());
    assert!(r.log().is_empty(), "Export while exporting: {:?}", r.log());
    assert!(f.ui.get_ed_export_cancel_enabled());
    f.click_at(f.ui.get_ed_export_cancel_at());
    assert_eq!(r.take_log(), ["cancel-export"]);
    // cancelling: Cancel is dead (disabled look, no second request) until the worker stops
    f.ui.set_export_cancelling(true);
    f.shot();
    assert!(f.ui.get_ed_export_cancel_visible() && !f.ui.get_ed_export_cancel_enabled());
    f.click_at(f.ui.get_ed_export_cancel_at());
    assert!(r.log().is_empty(), "Cancel while cancelling: {:?}", r.log());
    f.ui.set_export_cancelling(false);
    f.shot();
    for (p, want) in [(0.0, 0.0), (1.0, 1.0), (7.0, 1.0), (-1.0, 0.0)] {
        r.bar(true, p, "Exporting", "", "", false, false);
        let (fill, track) = (f.ui.get_ed_export_progress_width(), f.ui.get_ed_export_progress_track());
        assert!((fill / track - want).abs() < 0.01, "progress {p}: fill {fill} of {track}");
    }
    f.ui.set_recording(true);
    f.shot();
    assert!(!f.ui.get_ed_export_enabled());
    f.ui.set_recording(false);
    // done: the result, the link; Cancel is gone
    r.bar(false, 0.0, "", "Saved C:/v/a_edited.mp4 (12.3 MB)", "", false, true);
    assert!(f.ui.get_ed_export_result_visible() && f.ui.get_ed_export_reveal_visible() && !f.ui.get_ed_export_cancel_visible() && !f.ui.get_ed_export_progress_visible());
    assert_eq!(f.ui.get_ed_export_result_text().as_str(), "Saved C:/v/a_edited.mp4 (12.3 MB)");
    assert!(f.ui.get_ed_export_enabled(), "a finished export can be followed by another");
    f.click_at(f.ui.get_ed_export_reveal_at());
    assert_eq!(r.take_log(), ["reveal-export"]);
    // an error is not a link
    r.bar(false, 0.0, "", "ffmpeg exited with 1: boom", "", true, false);
    assert!(!f.ui.get_ed_export_reveal_visible());
}

#[test]
fn editing_controls_are_dead_while_exporting() {
    let r = Rig::new(true, 1100, 600, &[("C:/v/a.mp4", 10.0), ("C:/v/b.mp4", 20.0)]);
    let f = &r.f;
    f.click_track(0.3);
    f.click_at(f.ui.get_ed_split_at());
    f.click_track(0.7);
    f.click_at(f.ui.get_ed_split_at());
    r.take_log();
    assert!(f.ui.get_ed_split_enabled() && f.ui.get_ed_remove_enabled() && f.ui.get_ed_undo_enabled() && f.ui.get_ed_strip_add_enabled());
    let (segs, clips) = (r.segs(), f.ui.get_clips().row_count());
    assert_eq!((segs.len(), clips), (3, 2));
    f.click_track(0.5); // the timeline has the focus
    r.take_log();
    assert!(f.ui.get_ed_handles_drawn());
    r.bar(true, 0.1, "Exporting 10 %", "", "", false, false);
    // the trim handles are not drawn while they cannot be grabbed
    assert!(!f.ui.get_ed_handles_drawn() && f.ui.get_ed_handles_visible());
    assert!(!f.ui.get_ed_split_enabled() && !f.ui.get_ed_remove_enabled() && !f.ui.get_ed_undo_enabled() && !f.ui.get_ed_strip_add_enabled());
    // the buttons
    for p in [f.ui.get_ed_split_at(), f.ui.get_ed_remove_at(), f.ui.get_ed_undo_at(), f.ui.get_ed_add_at()] {
        f.click_at(p);
    }
    // the cards' own buttons
    for p in [f.ui.invoke_ed_card_left_at(1), f.ui.invoke_ed_card_right_at(0), f.ui.invoke_ed_card_remove_at(0), f.ui.invoke_ed_card_remove_at(1)] {
        f.click_at(p);
    }
    // the keys
    for k in ["s", "S"] {
        r.press(k);
    }
    r.press(Key::Delete);
    r.press(Key::Backspace);
    assert!(r.log().is_empty(), "an edit reached the session while exporting: {:?}", r.log());
    // the trim handles: pressing on one only seeks
    let part = r.segs()[1];
    f.drag_track(part.0, &[part.0 + 0.05, part.0 + 0.1]);
    let log = r.take_log();
    assert!(!log.is_empty() && log.iter().all(|l| l.starts_with("seek ")), "{log:?}");
    assert_eq!(r.segs(), segs, "a handle moved while exporting");
    // looking around still works: arrows, Home, selecting a clip
    r.press(Key::RightArrow);
    r.press(Key::Home);
    assert_eq!(r.take_log(), ["step 0.1", "seek 0.000"]);
    f.click_at(f.ui.invoke_ed_card_at(1));
    assert_eq!(r.take_log(), ["select 1"]);
    f.click_at(f.ui.invoke_ed_card_at(0)); // back to the cut clip
    r.take_log();
    // unlocked again: every one of them answers
    r.bar(false, 0.0, "", "", "", false, false);
    assert!(f.ui.get_ed_split_enabled() && f.ui.get_ed_undo_enabled() && f.ui.get_ed_strip_add_enabled());
    assert!(f.ui.get_ed_handles_drawn(), "the handles are back");
    f.click_at(f.ui.get_ed_add_at());
    assert_eq!(r.take_log(), ["add"]);
    f.click_at(f.ui.get_ed_undo_at());
    assert_eq!(r.take_log(), ["undo"]);
    f.click_at(f.ui.invoke_ed_card_remove_at(1));
    assert_eq!(r.take_log(), ["remove-clip 1"]);
    // a handle that is being dragged when the export starts stops moving at once
    f.click_track(0.2);
    r.take_log();
    let end = r.segs()[0].1;
    drag_steps(f, end, &[end - 0.1, end - 0.2, end - 0.3], |t| {
        if (t - (end - 0.1)).abs() < 1e-6 {
            f.ui.set_exporting(true); // the export starts in the middle of the drag
        }
    });
    let trims = r.take_log().into_iter().filter(|l| l.starts_with("trim ")).count();
    assert_eq!(trims, 1, "the handle kept moving after the export started");
}

#[test]
fn render_export_bar_states() {
    const LONG: &str = "ffmpeg exited with exit code: 1: [libx264 @ 000001] width not divisible by 2 (1281x721) | Error while opening encoder for output stream #0:0 - maybe incorrect parameters such as bit_rate, rate, width or height";
    for (name, light) in [("light", true), ("dark", false)] {
        for (w, h, suffix) in [(W, H, ""), (640, 480, "-640x480")] {
            let r = Rig::new(light, w, h, &[("C:/Videos/2026-10-24 03-31-12.mp4", 12.5)]);
            let mut shots: Vec<(&str, Shot)> = Vec::new();
            let mut state = |tag: &'static str, r: &Rig| {
                let shot = r.f.shot();
                shot.save_png(&format!("editor-export-{tag}{suffix}-{name}"));
                // the bar sits under the editor rows, inside the window, and its texts do not run into the buttons
                let ui = &r.f.ui;
                assert!(
                    ui.get_ed_export_bar_bottom() <= h as f32 && ui.get_ed_export_bar_top() > ui.get_ed_add_at().y,
                    "{tag}{suffix}: the bar is outside the window or on the clip strip"
                );
                assert!(ui.get_ed_export_at().x + 20.0 < w as f32 && ui.get_ed_export_at().y < h as f32, "{tag}{suffix}: Export is cut off");
                if ui.get_ed_export_reveal_visible() {
                    assert!(ui.get_ed_export_result_right() <= ui.get_ed_export_reveal_left(), "{tag}{suffix}: the result runs into Show in Videos");
                }
                shots.push((tag, shot));
            };
            state("idle", &r);
            r.bar(true, 0.42, "Exporting 42 %", "", "", false, false);
            state("exporting", &r);
            r.bar(true, 0.5, "Transcribing\u{2026}", "", "", false, false);
            state("transcribing", &r);
            r.bar(true, 0.5, "Cancelling\u{2026}", "", "", false, false);
            r.f.ui.set_export_cancelling(true); // Cancel is dimmed
            state("cancelling", &r);
            r.bar(false, 0.0, "", "Saved C:/Videos/2026-10-24 03-31-12_edited.mp4 (12.3 MB)", "", false, true);
            state("done", &r);
            r.bar(
                false,
                0.0,
                "",
                "Saved C:/Videos/a-rather-long-recording-name-that-goes-on_edited.mp4 (1234.5 MB)",
                "Could not delete the temporary file C:/Videos/2026-10-24 03-31-12_edited.part.mp4\nKept the version without subtitles: 2026-10-24 03-31-12_edited.mp4",
                false,
                true,
            );
            assert!(r.f.ui.get_ed_export_warning_height() > 0.0, "the warning has no room");
            state("done-warning", &r);
            r.bar(false, 0.0, "", LONG, "", true, false);
            state("error", &r);
            // every state looks different from the others (the Cancelling stage text differs from Transcribing)
            for i in 0..shots.len() {
                for j in i + 1..shots.len() {
                    assert!(shots[i].1.rgba != shots[j].1.rgba, "{} and {} render alike", shots[i].0, shots[j].0);
                }
            }
        }
    }
}

#[test]
fn editor_language_row_locked_on_en_model_with_reason() {
    let r = clip_rig();
    assert!(!r.ctl_enabled(LANG), "tiny.en: vi/ja are not selectable");
    assert_eq!(r.f.ui.get_ed_sub_lang_lock_text().as_str(), output_ui::ENGLISH_ONLY);
    assert_eq!(r.f.ui.get_sub_lang_index(), 1, "the row shows English, what whisper gets");
    r.pick(MODEL, 0, 3, 5); // small, multilingual
    assert_eq!(r.session.borrow().sub_model, recorder::editor::subtitles::ModelChoice::Small);
    assert!(r.ctl_enabled(LANG));
    assert_eq!(r.f.ui.get_ed_sub_lang_lock_text().as_str(), "");
}
