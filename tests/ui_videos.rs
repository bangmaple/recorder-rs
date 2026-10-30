//! Offscreen tests of Home > Videos (list, sort, details, actions, delete confirmation) in the real `ui/app.slint`.
mod common;
use common::ui::{capture, click, hover, install_platform, key, window, Shot};
use recorder::videos::{self, SortBy};
use slint::platform::Key;
use slint::{Model, ModelRc, VecModel};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, SystemTime};

slint::slint! {
    import { Palette } from "std-widgets.slint";
    import { App, Pt, VideoRow } from "../ui/app.slint";
    import { NotYetState } from "../ui/components/not-yet.slint";
    export { App, Pt, Palette, NotYetState, VideoRow }
}

const W: u32 = 720;
const H: u32 = 520;

struct Fixture {
    ui: App,
    size: (u32, u32),
    win: Rc<slint::platform::software_renderer::MinimalSoftwareWindow>,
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
        ui.set_page(0);
        ui.set_home_tab(1);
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
    fn click_row(&self, i: i32) {
        self.shot();
        self.click_at(self.ui.invoke_video_row_at(i));
    }
    fn tip(&self) -> (bool, String) {
        let s = self.ui.global::<NotYetState>();
        (s.get_visible(), s.get_text().to_string())
    }
}

fn row(name: &str) -> VideoRow {
    VideoRow { name: name.into(), size: "1.0 MB".into(), date: "2026-10-24 03:31".into(), deleting: false }
}

fn rows(names: &[&str]) -> ModelRc<VideoRow> {
    ModelRc::new(VecModel::from(names.iter().map(|n| row(n)).collect::<Vec<_>>()))
}

/// Same mapping as `src/main.rs`.
fn to_rows(entries: &[videos::VideoEntry]) -> ModelRc<VideoRow> {
    let v: Vec<VideoRow> = entries
        .iter()
        .map(|e| {
            let (name, size, date) = videos::row_strings(e);
            VideoRow { name: name.into(), size: size.into(), date: date.into(), deleting: false }
        })
        .collect();
    ModelRc::new(VecModel::from(v))
}

fn scratch(tag: &str) -> common::Scratch {
    common::scratch(&format!("ui-videos-{tag}"))
}

fn make(dir: &Path, name: &str, bytes: usize, age: Duration) {
    let p = dir.join(name);
    assert!(std::fs::write(&p, vec![0u8; bytes]).is_ok(), "write {p:?}");
    let f = std::fs::OpenOptions::new().write(true).open(&p).expect("open for mtime");
    f.set_modified(SystemTime::now() - age).expect("set mtime");
}

fn counter<A: 'static>(register: impl FnOnce(Box<dyn Fn(A)>)) -> Rc<RefCell<Vec<A>>> {
    let log = Rc::new(RefCell::new(Vec::new()));
    let l = log.clone();
    register(Box::new(move |a| l.borrow_mut().push(a)));
    log
}

fn counter0(register: impl FnOnce(Box<dyn Fn()>)) -> Rc<Cell<u32>> {
    let n = Rc::new(Cell::new(0));
    let c = n.clone();
    register(Box::new(move || c.set(c.get() + 1)));
    n
}

#[test]
fn rows_sorted_and_formatted() {
    let dir = scratch("rows");
    make(&dir, "a-old.mp4", 100, Duration::from_secs(3 * 3600));
    make(&dir, "b-mid.mp4", 2048, Duration::from_secs(3600));
    make(&dir, "c-new.mp4", 3_000_000, Duration::from_secs(60));
    let mut entries = videos::scan(&dir);
    videos::sort(&mut entries, SortBy::Date);
    let f = Fixture::new(true);
    f.ui.set_videos(to_rows(&entries));
    f.shot();

    let m = f.ui.get_videos();
    assert_eq!(m.row_count(), 3);
    let names: Vec<String> = m.iter().map(|r| r.name.to_string()).collect();
    assert_eq!(names, ["c-new.mp4", "b-mid.mp4", "a-old.mp4"]);
    let sizes: Vec<String> = m.iter().map(|r| r.size.to_string()).collect();
    assert_eq!(sizes, ["2.9 MB", "2.0 KB", "100 B"]);
    for (r, e) in m.iter().zip(&entries) {
        assert_eq!(r.date.to_string(), videos::format_date(e.modified));
        assert_eq!(r.size.to_string(), videos::format_size(e.size_bytes));
        assert_eq!(r.date.len(), 16);
    }
    // by name and by size the same files come back in the other orders
    videos::sort(&mut entries, SortBy::Name);
    assert_eq!(entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["a-old.mp4", "b-mid.mp4", "c-new.mp4"]);
    videos::sort(&mut entries, SortBy::Size);
    assert_eq!(entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["c-new.mp4", "b-mid.mp4", "a-old.mp4"]);

    // all three rows are inside the list frame
    let (top, bottom) = (f.ui.get_vid_list_top(), f.ui.get_vid_list_bottom());
    for i in 0..3 {
        let p = f.ui.invoke_video_row_at(i);
        assert!(p.y > top && p.y < bottom, "row {i} at {} outside list {top}..{bottom}", p.y);
    }
    assert_eq!(f.ui.get_empty_text().as_str(), "");
    common::cleanup(&dir);
}

#[test]
fn empty_folder_message() {
    let dir = scratch("empty");
    let f = Fixture::new(true);
    f.ui.set_videos_dir(dir.to_string_lossy().as_ref().into());
    f.ui.set_videos(to_rows(&videos::scan(&dir)));
    let with_msg = f.shot();
    assert_eq!(f.ui.get_empty_text().to_string(), format!("No recordings in {}", dir.display()));
    // a missing folder reads the same
    let gone = dir.join("missing");
    f.ui.set_videos_dir(gone.to_string_lossy().as_ref().into());
    f.ui.set_videos(to_rows(&videos::scan(&gone)));
    f.shot();
    assert_eq!(f.ui.get_empty_text().to_string(), format!("No recordings in {}", gone.display()));
    // the message is drawn inside the list frame: it differs from an empty frame of the same size
    f.ui.set_videos_dir("".into());
    let blank = f.shot();
    let (l, r, t, b) = (f.ui.get_vid_list_left() as u32, f.ui.get_vid_list_right() as u32, f.ui.get_vid_list_top() as u32, f.ui.get_vid_list_bottom() as u32);
    let differs = (t + 2..b - 2).any(|y| (l + 2..r - 2).any(|x| with_msg.pixel(x, y) != blank.pixel(x, y)));
    assert!(differs, "empty-folder message not drawn");
    // with files the message is gone
    f.ui.set_videos(rows(&["a.mp4"]));
    f.shot();
    assert_eq!(f.ui.get_empty_text().as_str(), "");
    common::cleanup(&dir);
}

#[test]
fn delete_requires_confirmation() {
    let f = Fixture::new(true);
    f.ui.set_videos(rows(&["a.mp4", "b.mp4"]));
    let deleted = counter(|cb| f.ui.on_delete_video(move |i, n| cb((i, n.to_string()))));
    let selected = counter(|cb| f.ui.on_selection_changed(move |i| cb(i)));
    f.shot();

    // nothing selected: the Delete button does nothing
    f.click_at(f.ui.get_vid_delete_at());
    assert!(!f.ui.get_confirm_open());

    f.click_row(1);
    assert_eq!(f.ui.get_selected_video(), 1);
    assert_eq!(*selected.borrow(), [1]);

    // Delete only opens the dialog
    f.click_at(f.ui.get_vid_delete_at());
    assert!(f.ui.get_confirm_open());
    assert_eq!(f.ui.get_confirm_message().as_str(), r#"Move "b.mp4" to the Recycle Bin?"#);
    assert!(deleted.borrow().is_empty());

    // Cancel
    f.click_at(f.ui.get_vid_cancel_at());
    assert!(!f.ui.get_confirm_open());
    assert!(deleted.borrow().is_empty());

    // Escape
    f.click_at(f.ui.get_vid_delete_at());
    assert!(f.ui.get_confirm_open());
    key(&f.win, Key::Escape);
    f.shot();
    assert!(!f.ui.get_confirm_open(), "Escape did not close the dialog");
    assert!(deleted.borrow().is_empty());

    // click on the dimmed backdrop cancels too
    f.click_at(f.ui.get_vid_delete_at());
    assert!(f.ui.get_confirm_open());
    f.click_at(Pt { x: 5.0, y: 5.0 });
    assert!(!f.ui.get_confirm_open());
    assert!(deleted.borrow().is_empty());

    // the list behind the open dialog does not react
    f.click_at(f.ui.get_vid_delete_at());
    f.click_row(0);
    assert_eq!(f.ui.get_selected_video(), 1, "modal dialog let a click through to the list");

    // Confirm emits once, for the selected index, and closes
    f.click_at(f.ui.get_vid_confirm_at());
    assert!(!f.ui.get_confirm_open());
    assert_eq!(*deleted.borrow(), [(1, "b.mp4".to_string())]);

    // the model changing under an open dialog (rescan) closes it instead of deleting another file
    f.click_at(f.ui.get_vid_delete_at());
    assert!(f.ui.get_confirm_open());
    f.ui.set_videos(rows(&["b.mp4"]));
    f.shot();
    assert!(!f.ui.get_confirm_open());
    assert_eq!(deleted.borrow().len(), 1);
}

#[test]
fn delete_blocked_for_active_recording_and_busy() {
    let f = Fixture::new(true);
    f.ui.set_videos(rows(&["a.mp4", "b.mp4"]));
    f.ui.set_recording_name("a.mp4".into());
    let deleted = counter(|cb| f.ui.on_delete_video(move |i, n| cb((i, n.to_string()))));
    let played = counter(|cb| f.ui.on_play_video(move |i| cb(i)));
    f.shot();

    f.click_row(0);
    f.click_at(f.ui.get_vid_delete_at());
    assert!(!f.ui.get_confirm_open(), "file being recorded can be deleted");
    let d = f.ui.get_vid_delete_at();
    hover(&f.win, d.x, d.y);
    f.shot();
    assert_eq!(f.tip(), (true, "Being recorded".to_string()));
    // Play is still allowed while recording
    f.click_at(f.ui.get_vid_play_at());
    assert_eq!(*played.borrow(), [0]);

    // another file can be deleted
    f.click_row(1);
    f.click_at(f.ui.get_vid_delete_at());
    assert!(f.ui.get_confirm_open());
    f.click_at(f.ui.get_vid_cancel_at());

    // busy blocks Play and Delete
    f.ui.set_busy(true);
    f.shot();
    f.click_at(f.ui.get_vid_play_at());
    f.click_at(f.ui.get_vid_delete_at());
    assert_eq!(played.borrow().len(), 1);
    assert!(!f.ui.get_confirm_open());
    assert!(deleted.borrow().is_empty());
}

#[test]
fn actions_sort_and_edit() {
    let f = Fixture::new(true);
    f.ui.set_videos(rows(&["a.mp4", "b.mp4"]));
    let played = counter(|cb| f.ui.on_play_video(move |i| cb(i)));
    let edited = Rc::new(RefCell::new(Vec::<(i32, String)>::new()));
    let e = edited.clone();
    f.ui.on_edit_video(move |i, name| e.borrow_mut().push((i, name.to_string())));
    let folder = counter0(|cb| f.ui.on_open_folder(move || cb()));
    let sorted = counter0(|cb| f.ui.on_sort_changed(move || cb()));
    f.shot();

    // nothing selected: Play and Edit do nothing, Open folder works
    f.click_at(f.ui.get_vid_play_at());
    f.click_at(f.ui.get_vid_edit_at());
    assert!(played.borrow().is_empty() && edited.borrow().is_empty());
    f.click_at(f.ui.get_vid_folder_at());
    assert_eq!(folder.get(), 1);
    f.click_at(f.ui.get_vid_link_at());
    assert_eq!(folder.get(), 2, "folder path line is not clickable");

    f.click_row(0);
    f.click_at(f.ui.get_vid_play_at());
    assert_eq!(*played.borrow(), [0]);
    // Edit reports the row and its file name (Rust re-checks both), and has no "not available" hint any more
    f.click_at(f.ui.get_vid_edit_at());
    assert_eq!(*edited.borrow(), [(0, "a.mp4".to_string())]);
    let e = f.ui.get_vid_edit_at();
    hover(&f.win, e.x, e.y);
    f.shot();
    assert!(!f.tip().0, "{:?}", f.tip());

    // sort menu: Date -> Name
    assert_eq!(f.ui.get_sort_index(), 0);
    f.click_at(f.ui.get_vid_sort_at());
    key(&f.win, Key::DownArrow);
    f.shot();
    key(&f.win, "\n");
    f.shot();
    assert_eq!((f.ui.get_sort_index(), sorted.get()), (1, 1));
}

#[test]
fn long_name_elides() {
    let long: String = format!("{}.mp4", "x".repeat(86));
    assert_eq!(long.len(), 90);
    let render = |first: &str| {
        let f = Fixture::new(true);
        f.ui.set_videos(rows(&[first, "b.mp4"]));
        let s = f.shot();
        let y = f.ui.invoke_video_row_at(0).y as u32;
        let g = (
            f.ui.get_vid_list_left() as u32,
            f.ui.get_vid_list_right() as u32,
            f.ui.get_vid_list_top() as u32,
            f.ui.get_vid_list_bottom() as u32,
        );
        (s, y, g)
    };
    let (long_shot, y, (l, r, _, _)) = render(&long);
    let (short_shot, _, _) = render("short.mp4");

    // 1. nothing is painted outside the list frame, in the row band
    let band = y - 14..y + 14;
    let outside_bg = long_shot.pixel(r + 6, y);
    for yy in band.clone() {
        for x in r + 1..W {
            assert_eq!(long_shot.pixel(x, yy), outside_bg, "overflow at ({x},{yy}) right of the list (right edge {r})");
        }
    }
    // 2. the long name stays out of the size and date columns (identical to the short-name render)
    let (size_x, _) = (r - 12 - 120 - 12 - 70, 0);
    for yy in band {
        for x in size_x..r - 1 {
            assert_eq!(long_shot.pixel(x, yy), short_shot.pixel(x, yy), "long name reaches size/date columns at ({x},{yy})");
        }
    }
    // 3. the name column is filled and ends in an ellipsis: near the last ink the glyphs are dots
    //    (a few pixel rows), whereas a merely clipped run of x would be a full x-height tall
    let name_zone_end = size_x - 12;
    let bg = long_shot.pixel(l + 6, y);
    let ink_at = |x: u32| (y - 10..y + 10).filter(|&yy| long_shot.pixel(x, yy) != bg).count();
    let last = (l + 4..name_zone_end).rev().find(|&x| ink_at(x) > 0).expect("no name text drawn");
    assert!(last + 14 > name_zone_end, "name does not fill its column (ink ends at {last}, column ends at {name_zone_end})");
    let rows_with_ink = (y - 10..y + 10).filter(|&yy| (last - 5..=last).any(|x| long_shot.pixel(x, yy) != bg)).count();
    assert!(rows_with_ink <= 4, "name ends in {rows_with_ink} ink rows: clipped, not elided with an ellipsis");
}

#[test]
fn videos_snapshot_light_dark() {
    for (light, name) in [(true, "videos-light"), (false, "videos-dark")] {
        let f = Fixture::new(light);
        f.ui.set_videos_dir(r"C:\Users\Administrator\Videos".into());
        let names = ["rec_2026-10-24_03-31-26.mp4", "rec_2026-10-24_03-29-39.mp4", "rec_2026-10-24_02-55-10.mp4", "rec_2026-10-23_21-12-04.mp4"];
        f.ui.set_videos(rows(&names));
        f.ui.set_selected_video(0);
        f.ui.set_selected_details(ModelRc::new(VecModel::from(
            ["3840×2160", "60 fps", "hevc", "aac", "0:00:07", "3.4 Mbps"].map(slint::SharedString::from).to_vec(),
        )));
        let s = f.shot();
        s.save_png(name);
        // list, badges and buttons are drawn: the page is not blank
        assert!(s.mean_luma() > 1.0);
        let page_luma = common::ui::luma(&s.pixel(W - 6, H / 2));
        assert_eq!(page_luma < 128.0, !light, "scheme not applied");

        // the confirmation dialog over the page, with a long name that has to wrap or elide inside the card
        f.ui.set_videos(rows(&["rec_2026-10-24_03-31-26_with_a_very_long_descriptive_name_that_goes_on_and_on.mp4", "b.mp4"]));
        f.ui.set_selected_video(0);
        f.click_at(f.ui.get_vid_delete_at());
        let d = f.shot();
        d.save_png(&format!("{name}-confirm"));
        assert!(f.ui.get_confirm_open());
        let (cx, cy) = (f.ui.get_vid_confirm_at(), f.ui.get_vid_cancel_at());
        assert!(cx.x < W as f32 - 8.0 && cy.x > 8.0 && cx.y < H as f32 - 8.0, "dialog buttons outside the window");
        assert!(d.mean_luma() != s.mean_luma(), "dialog not drawn");
    }
}

#[test]
fn videos_empty_snapshot_light_dark() {
    for (light, name) in [(true, "videos-empty-light"), (false, "videos-empty-dark")] {
        let f = Fixture::new(light);
        f.ui.set_videos_dir(r"C:\Users\Administrator\Videos".into());
        f.ui.set_videos(rows(&[]));
        f.shot().save_png(name);
    }
}

#[test]
#[ignore = "needs ffmpeg and ffprobe on PATH"]
fn details_badges_from_probe() {
    // Needs ffmpeg + ffprobe on PATH; libx264 only (no hardware encoder).
    let dir = scratch("badges");
    let clip = common::gen(&dir, "clip.mp4", common::Spec::new(640, 360, 30, 2));
    let (tx, rx) = std::sync::mpsc::channel();
    videos::probe_badges_async(clip.clone(), move |p, b| {
        let _ = tx.send((p, b));
    });
    let (p, badges) = rx.recv_timeout(Duration::from_secs(3)).expect("probe result within 3 s");
    assert_eq!(p, clip);
    let badges = badges.expect("probe succeeded");
    assert_eq!(badges[..5], ["640×360", "30 fps", "h264", "aac", "0:00:02"]);
    assert!(badges.get(5).is_some_and(|b| b.ends_with(" Mbps")), "{badges:?}");
    common::cleanup(&dir);
}

#[test]
fn videos_fit_at_minimum_size() {
    for light in [true, false] {
        let f = Fixture::sized(light, 640, 480);
        f.ui.set_videos(rows(&["a.mp4", "b.mp4", "c.mp4", "d.mp4", "e.mp4", "f.mp4"]));
        f.ui.set_selected_video(0);
        f.ui.set_selected_details(ModelRc::new(VecModel::from(
            ["3840×2160", "60 fps", "hevc", "aac", "0:00:07", "3.4 Mbps"].map(slint::SharedString::from).to_vec(),
        )));
        let s = f.shot();
        s.save_png(if light { "videos-640x480-light" } else { "videos-640x480-dark" });
        let bottom = f.ui.get_content_bottom();
        let del = f.ui.get_vid_delete_at();
        assert!(del.y + 18.0 <= bottom + 0.5, "buttons ({}) below the content area ({bottom})", del.y + 18.0);
        let list_h = f.ui.get_vid_list_bottom() - f.ui.get_vid_list_top();
        assert!(list_h >= 72.0, "list only {list_h}px tall");
        assert!(f.ui.get_vid_list_right() <= 640.0 - 12.0 + 0.5, "list sticks out right: {}", f.ui.get_vid_list_right());
    }
}

fn changed_row(name: &str, size: &str) -> VideoRow {
    VideoRow { name: name.into(), size: size.into(), date: "2026-10-24 03:35".into(), deleting: false }
}

#[test]
fn dialog_survives_row_updates_and_closes_only_when_its_row_is_gone() {
    let f = Fixture::new(true);
    let model = Rc::new(VecModel::from(vec![row("a.mp4"), row("b.mp4"), row("c.mp4")]));
    f.ui.set_videos(ModelRc::from(model.clone()));
    let deleted = counter(|cb| f.ui.on_delete_video(move |i, n| cb((i, n.to_string()))));
    f.click_row(1);
    f.click_at(f.ui.get_vid_delete_at());
    assert!(f.ui.get_confirm_open());

    // the recording (row 0) grows: that row is rewritten in place
    model.set_row_data(0, changed_row("a.mp4", "9.0 MB"));
    f.shot();
    assert!(f.ui.get_confirm_open(), "row update closed the dialog");
    assert_eq!(f.ui.get_confirm_message().as_str(), r#"Move "b.mp4" to the Recycle Bin?"#);

    // a rescan that only changes content (same files) must not dismiss it either, even as a new model
    f.ui.set_videos(rows(&["a.mp4", "b.mp4", "c.mp4"]));
    f.shot();
    assert!(f.ui.get_confirm_open(), "content-only model replacement closed the dialog");

    // another row disappears below: still open
    f.ui.set_videos(rows(&["a.mp4", "b.mp4"]));
    f.shot();
    assert!(f.ui.get_confirm_open());

    // the dialog's own row goes away: it closes and nothing is deleted
    f.ui.set_videos(rows(&["a.mp4", "c.mp4"]));
    f.shot();
    assert!(!f.ui.get_confirm_open(), "dialog stayed open for a row that no longer exists");
    assert!(deleted.borrow().is_empty());

    // same through the shared model
    let model = Rc::new(VecModel::from(vec![row("a.mp4"), row("b.mp4")]));
    f.ui.set_videos(ModelRc::from(model.clone()));
    f.ui.set_selected_video(1);
    f.click_at(f.ui.get_vid_delete_at());
    assert!(f.ui.get_confirm_open());
    model.remove(1);
    f.shot();
    assert!(!f.ui.get_confirm_open());
}

#[test]
fn modal_swallows_keys_and_focus_returns_to_delete() {
    let f = Fixture::new(true);
    f.ui.set_videos(rows(&["a.mp4", "b.mp4"]));
    let deleted = counter(|cb| f.ui.on_delete_video(move |i, n| cb((i, n.to_string()))));
    let played = counter(|cb| f.ui.on_play_video(move |i| cb(i)));
    let folder = counter0(|cb| f.ui.on_open_folder(move || cb()));
    f.click_row(0);
    f.click_at(f.ui.get_vid_delete_at());
    assert!(f.ui.get_confirm_open());
    // Tab and the arrows must not reach the Play / Open folder / Delete buttons behind the backdrop
    // (Enter and Space activate the dialog's own focused button: see dialog_is_keyboard_operable...)
    for k in [Key::Tab.into(), Key::Tab.into(), Key::DownArrow.into(), Key::Backtab.into(), Key::Backtab.into()] {
        let k: slint::SharedString = k;
        key(&f.win, k);
        f.shot();
    }
    assert!(f.ui.get_confirm_open());
    assert!(played.borrow().is_empty() && folder.get() == 0 && deleted.borrow().is_empty());
    // Escape closes and focus is back on Delete: Enter opens the dialog again
    key(&f.win, Key::Escape);
    f.shot();
    assert!(!f.ui.get_confirm_open());
    key(&f.win, "\n");
    f.shot();
    assert!(f.ui.get_confirm_open(), "focus did not return to the Delete button");
}

#[test]
fn delete_disabled_while_moving_to_recycle_bin() {
    let f = Fixture::new(true);
    let deleted = counter(|cb| f.ui.on_delete_video(move |i, n| cb((i, n.to_string()))));
    // two deletes in flight at once: both files are guarded, others are not
    let model = Rc::new(VecModel::from(vec![row("a.mp4"), row("b.mp4"), row("c.mp4")]));
    f.ui.set_videos(ModelRc::from(model.clone()));
    let flag = |i: usize, on: bool| {
        let mut r = model.row_data(i).expect("row");
        r.deleting = on;
        model.set_row_data(i, r);
    };
    flag(1, true);
    flag(2, true);
    f.click_row(1);
    assert!(!f.ui.get_vid_delete_enabled());
    f.click_at(f.ui.get_vid_delete_at());
    assert!(!f.ui.get_confirm_open());
    let d = f.ui.get_vid_delete_at();
    hover(&f.win, d.x, d.y);
    f.shot();
    assert_eq!(f.tip(), (true, "Moving to the Recycle Bin…".to_string()));
    f.click_row(2);
    assert!(!f.ui.get_vid_delete_enabled(), "second in-flight file is not guarded");
    // another file is not affected; B finishing frees only B, C stays guarded
    f.click_row(0);
    assert!(f.ui.get_vid_delete_enabled());
    flag(1, false);
    f.click_row(1);
    assert!(f.ui.get_vid_delete_enabled());
    f.click_row(2);
    assert!(!f.ui.get_vid_delete_enabled(), "B's completion cleared C's guard");
    assert!(deleted.borrow().is_empty());
}

/// WCAG 2.x relative luminance of an sRGB pixel.
fn rel_lum(p: [u8; 3]) -> f64 {
    let lin = |c: u8| {
        let c = c as f64 / 255.0;
        if c <= 0.03928 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * lin(p[0]) + 0.7152 * lin(p[1]) + 0.0722 * lin(p[2])
}

fn contrast(a: [u8; 3], b: [u8; 3]) -> f64 {
    let (la, lb) = (rel_lum(a), rel_lum(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

#[test]
fn contrast_helper_matches_wcag_reference_values() {
    assert!((contrast([0, 0, 0], [255, 255, 255]) - 21.0).abs() < 1e-9);
    assert!((contrast([255, 255, 255], [255, 255, 255]) - 1.0).abs() < 1e-9);
    // white on #dc2626 (red-600) is 4.83:1
    assert!((contrast([255, 255, 255], [0xdc, 0x26, 0x26]) - 4.83).abs() < 0.01);
}

#[test]
fn confirm_button_label_meets_wcag_aa_in_both_schemes() {
    for (light, name) in [(true, "light"), (false, "dark")] {
        let f = Fixture::new(light);
        f.ui.set_videos(rows(&["a.mp4", "b.mp4"]));
        f.click_row(0);
        f.click_at(f.ui.get_vid_delete_at());
        assert!(f.ui.get_confirm_open());
        hover(&f.win, 1.0, 1.0); // no hover tint on the button
        let s = f.shot();
        let c = f.ui.get_vid_confirm_at();
        let (cx, cy) = (c.x as u32, c.y as u32);
        let px: Vec<[u8; 3]> = (cy - 8..cy + 8).flat_map(|y| (cx - 60..cx + 60).map(move |x| (x, y))).map(|(x, y)| s.pixel(x, y)).collect();
        // the button fill is the most common colour in the box; the label pixel is the one farthest from it
        let bg = *px.iter().max_by_key(|p| px.iter().filter(|q| q == p).count()).expect("pixels");
        let fg = *px.iter().max_by(|a, b| contrast(**a, bg).total_cmp(&contrast(**b, bg))).expect("pixels");
        let ratio = contrast(bg, fg);
        assert!(ratio >= 4.5, "{name}: confirm label {fg:?} on {bg:?} is {ratio:.2}:1, below WCAG AA 4.5:1");
    }
}

#[test]
fn long_file_name_stays_on_one_line_inside_the_dialog_card() {
    let name = format!("rec_2026-10-24_03-31-26_{}.mp4", "x".repeat(62));
    assert_eq!(name.len(), 90);
    for light in [true, false] {
        let f = Fixture::new(light);
        f.ui.set_videos(rows(&[&name, "b.mp4"]));
        f.click_row(0);
        f.click_at(f.ui.get_vid_delete_at());
        let s = f.shot();
        assert_eq!(f.ui.get_confirm_message().to_string(), format!(r#"Move "{name}" to the Recycle Bin?"#));
        let (l, r, t, b) = (f.ui.get_vid_card_left(), f.ui.get_vid_card_right(), f.ui.get_vid_card_top(), f.ui.get_vid_card_bottom());
        assert!(l >= 0.0 && r <= W as f32 && t >= 0.0 && b <= H as f32, "card {l},{t}..{r},{b} outside the {W}x{H} window");
        // one clean line: no wrapping, nothing left alone on a line
        assert!(f.ui.get_vid_message_height() < 24.0, "message is {}px tall: it wrapped", f.ui.get_vid_message_height());
        // the text stops inside the card's padding (20 px)
        assert!(f.ui.get_vid_message_right() <= r - 20.0 + 0.5, "message ends at {} past the card padding (card right {r})", f.ui.get_vid_message_right());
        // and nothing is painted in the right padding of the card
        let (r, t, b) = (r as u32, t as u32, b as u32);
        for y in t + 12..b - 12 {
            for x in r - 19..r - 3 {
                assert_eq!(s.pixel(x, y), s.pixel(r - 10, y), "ink in the card's right padding at ({x},{y})");
            }
        }
    }
}

fn entry(name: &str, size: u64) -> videos::VideoEntry {
    videos::VideoEntry { path: PathBuf::from(format!("C:/v/{name}")), name: name.into(), size_bytes: size, modified: SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000) }
}

/// What `apply_scan` in src/main.rs does when the list changes under an open dialog.
fn apply_scan_like(f: &Fixture, model: &VecModel<VideoRow>, old: &[videos::VideoEntry], new: &[videos::VideoEntry]) {
    let dialog = f.ui.get_confirm_open().then(|| recorder::videos_state::remap_dialog(old, new, f.ui.get_confirm_name().as_str()));
    model.set_vec(new.iter().map(|e| row(&e.name)).collect::<Vec<_>>());
    if let Some(i) = dialog {
        f.ui.set_confirm_index(i.map_or(-1, |i| i as i32));
    }
}

#[test]
fn row_added_above_keeps_the_dialog_on_the_same_file() {
    let f = Fixture::new(true);
    let old = vec![entry("a.mp4", 1), entry("b.mp4", 2), entry("c.mp4", 3)];
    let model = Rc::new(VecModel::from(old.iter().map(|e| row(&e.name)).collect::<Vec<_>>()));
    f.ui.set_videos(ModelRc::from(model.clone()));
    let deleted = counter(|cb| f.ui.on_delete_video(move |i, n| cb((i, n.to_string()))));
    f.click_row(1);
    f.click_at(f.ui.get_vid_delete_at());
    assert!(f.ui.get_confirm_open());

    // a new recording appears at the top: b.mp4 moves from row 1 to row 2
    let mut new = old.clone();
    new.insert(0, entry("z.mp4", 9));
    apply_scan_like(&f, &model, &old, &new);
    f.ui.set_selected_video(2); // the selection follows its file, as `select_path` does
    f.shot();
    assert!(f.ui.get_confirm_open(), "dialog closed when a row was added above it");
    assert_eq!((f.ui.get_confirm_index(), f.ui.get_confirm_message().to_string()), (2, r#"Move "b.mp4" to the Recycle Bin?"#.to_string()));
    f.click_at(f.ui.get_vid_confirm_at());
    assert_eq!(*deleted.borrow(), [(2, "b.mp4".to_string())], "confirm must delete b.mp4 at its new row");
}

#[test]
fn same_name_recreated_in_one_scan_closes_the_dialog() {
    let f = Fixture::new(true);
    let old = vec![entry("a.mp4", 1), entry("b.mp4", 2)];
    let model = Rc::new(VecModel::from(old.iter().map(|e| row(&e.name)).collect::<Vec<_>>()));
    f.ui.set_videos(ModelRc::from(model.clone()));
    let deleted = counter(|cb| f.ui.on_delete_video(move |i, n| cb((i, n.to_string()))));
    f.click_row(1);
    f.click_at(f.ui.get_vid_delete_at());
    assert!(f.ui.get_confirm_open());
    // b.mp4 was deleted and recorded again between two scans: same name, same row, other size
    apply_scan_like(&f, &model, &old, &[entry("a.mp4", 1), entry("b.mp4", 5000)]);
    f.shot();
    assert!(!f.ui.get_confirm_open(), "dialog stayed open on a file that was replaced");
    assert!(deleted.borrow().is_empty());
}

#[test]
fn dialog_closed_by_a_vanished_row_hands_focus_back_to_delete() {
    let f = Fixture::new(true);
    f.ui.set_videos(rows(&["a.mp4", "b.mp4", "c.mp4"]));
    let _deleted = counter(|cb| f.ui.on_delete_video(move |i, n| cb((i, n.to_string()))));
    f.click_row(1);
    f.click_at(f.ui.get_vid_delete_at());
    assert!(f.ui.get_confirm_open());
    // b.mp4 disappears in a rescan: the dialog closes by itself; the selection is c.mp4 now
    f.ui.set_videos(rows(&["a.mp4", "c.mp4"]));
    f.shot();
    assert!(!f.ui.get_confirm_open());
    assert_eq!(f.ui.get_selected_video(), 1);
    key(&f.win, "\n");
    f.shot();
    assert!(f.ui.get_confirm_open(), "focus did not return to the Delete button after the dialog closed by itself");
    assert_eq!(f.ui.get_confirm_message().to_string(), r#"Move "c.mp4" to the Recycle Bin?"#);
}

fn many(n: usize) -> Vec<String> {
    (0..n).map(|i| format!("clip-{i:02}.mp4")).collect()
}

#[test]
fn list_keys_move_the_selection() {
    let f = Fixture::new(true);
    let names = many(6);
    f.ui.set_videos(rows(&names.iter().map(String::as_str).collect::<Vec<_>>()));
    let selected = counter(|cb| f.ui.on_selection_changed(move |i| cb(i)));
    f.click_row(2);
    assert_eq!(f.ui.get_selected_video(), 2);
    let press = |k: Key, want: i32| {
        key(&f.win, k);
        f.shot();
        assert_eq!(f.ui.get_selected_video(), want);
    };
    press(Key::DownArrow, 3);
    press(Key::UpArrow, 2);
    press(Key::Home, 0);
    press(Key::UpArrow, 0); // stops at the first row
    press(Key::End, 5);
    press(Key::DownArrow, 5); // stops at the last row
    press(Key::UpArrow, 4);
    // Rust is told about every change (it probes the file)
    assert_eq!(*selected.borrow(), [2, 3, 2, 0, 5, 4]);
    // nothing selected: Down picks the first row
    f.ui.set_selected_video(-1);
    f.shot();
    press(Key::DownArrow, 0);
}

#[test]
fn list_keys_scroll_the_selection_into_view() {
    let f = Fixture::new(true);
    let names = many(40);
    f.ui.set_videos(rows(&names.iter().map(String::as_str).collect::<Vec<_>>()));
    f.click_row(0);
    let visible = f.ui.get_vid_list_bottom() - f.ui.get_vid_list_top() - 2.0;
    assert!(visible < 40.0 * 36.0, "test needs a list that scrolls");
    let in_view = |i: usize| {
        let scroll = f.ui.get_vid_list_scroll();
        let (top, bottom) = (i as f32 * 36.0, (i + 1) as f32 * 36.0);
        assert!(top >= scroll - 0.5 && bottom <= scroll + visible + 0.5, "row {i} ({top}..{bottom}) outside the viewport {scroll}..{}", scroll + visible);
    };
    for i in 1..40 {
        key(&f.win, Key::DownArrow);
        f.shot();
        assert_eq!(f.ui.get_selected_video(), i as i32);
        in_view(i);
    }
    key(&f.win, Key::Home);
    f.shot();
    in_view(0);
    assert_eq!(f.ui.get_vid_list_scroll(), 0.0);
    key(&f.win, Key::End);
    f.shot();
    in_view(39);
    for i in (0..39).rev() {
        key(&f.win, Key::UpArrow);
        f.shot();
        in_view(i);
    }
}

#[test]
fn delete_key_opens_the_dialog_only_when_delete_is_enabled() {
    let f = Fixture::new(true);
    f.ui.set_videos(rows(&["a.mp4", "b.mp4", "c.mp4"]));
    let deleted = counter(|cb| f.ui.on_delete_video(move |i, n| cb((i, n.to_string()))));
    f.click_row(1);
    key(&f.win, Key::Delete);
    f.shot();
    assert!(f.ui.get_confirm_open(), "Delete key did not open the dialog");
    assert_eq!(f.ui.get_confirm_message().to_string(), r#"Move "b.mp4" to the Recycle Bin?"#);
    assert!(deleted.borrow().is_empty(), "the key must only ask, not delete");
    f.click_at(f.ui.get_vid_cancel_at());

    // the file being recorded, a busy app: Delete is disabled, so is the key
    f.ui.set_recording_name("b.mp4".into());
    f.click_row(1);
    key(&f.win, Key::Delete);
    f.shot();
    assert!(!f.ui.get_confirm_open(), "Delete key opened the dialog for the recording");
    f.ui.set_recording_name("".into());
    f.ui.set_busy(true);
    f.click_row(1);
    key(&f.win, Key::Delete);
    f.shot();
    assert!(!f.ui.get_confirm_open(), "Delete key opened the dialog while busy");
    f.ui.set_busy(false);
    // nothing selected
    f.ui.set_selected_video(-1);
    f.shot();
    key(&f.win, Key::Delete);
    f.shot();
    assert!(!f.ui.get_confirm_open());
    assert!(deleted.borrow().is_empty());
}

#[test]
fn enter_plays_the_selected_row() {
    let f = Fixture::new(true);
    f.ui.set_videos(rows(&["a.mp4", "b.mp4"]));
    let played = counter(|cb| f.ui.on_play_video(move |i| cb(i)));
    f.click_row(1);
    key(&f.win, Key::Return);
    f.shot();
    assert_eq!(*played.borrow(), [1]);
    key(&f.win, Key::UpArrow);
    key(&f.win, Key::Return);
    f.shot();
    assert_eq!(*played.borrow(), [1, 0]);
    // busy: Play is disabled, so is Enter
    f.ui.set_busy(true);
    f.shot();
    key(&f.win, Key::Return);
    f.shot();
    assert_eq!(played.borrow().len(), 2, "Enter played while busy");
    f.ui.set_busy(false);
    // no selection: nothing to play
    f.ui.set_selected_video(-1);
    f.shot();
    key(&f.win, Key::Return);
    f.shot();
    assert_eq!(played.borrow().len(), 2);
}

/// Contrast of the label against the fill inside a box around `c`: the fill is the most common colour, the label is the farthest pixel.
fn label_contrast(s: &Shot, c: (f32, f32), half_w: u32, half_h: u32) -> (f64, [u8; 3], [u8; 3]) {
    let (cx, cy) = (c.0 as u32, c.1 as u32);
    let px: Vec<[u8; 3]> = (cy - half_h..cy + half_h).flat_map(|y| (cx - half_w..cx + half_w).map(move |x| (x, y))).map(|(x, y)| s.pixel(x, y)).collect();
    let bg = *px.iter().max_by_key(|p| px.iter().filter(|q| q == p).count()).expect("pixels");
    let fg = *px.iter().max_by(|a, b| contrast(**a, bg).total_cmp(&contrast(**b, bg))).expect("pixels");
    (contrast(bg, fg), fg, bg)
}

#[test]
fn quiet_delete_button_label_meets_wcag_aa_in_both_schemes_and_on_hover() {
    for (light, name) in [(true, "light"), (false, "dark")] {
        let f = Fixture::new(light);
        f.ui.set_videos(rows(&["a.mp4", "b.mp4"]));
        f.click_row(0);
        let d = f.ui.get_vid_delete_at();
        for hovered in [false, true] {
            if hovered {
                hover(&f.win, d.x, d.y);
            } else {
                hover(&f.win, 1.0, 1.0);
            }
            let s = f.shot();
            let (ratio, fg, bg) = label_contrast(&s, (d.x, d.y), 36, 8);
            assert!(ratio >= 4.5, "{name} (hover {hovered}): Delete label {fg:?} on {bg:?} is {ratio:.2}:1, below WCAG AA 4.5:1");
        }
    }
}

#[test]
fn closed_dialog_does_not_steal_focus_on_later_list_changes() {
    let f = Fixture::new(true);
    f.ui.set_videos(rows(&["a.mp4", "b.mp4", "c.mp4"]));
    f.click_row(1);
    f.click_at(f.ui.get_vid_delete_at());
    assert!(f.ui.get_confirm_open());
    f.click_at(f.ui.get_vid_cancel_at());
    f.shot();
    assert!(!f.ui.get_confirm_open());
    assert_eq!(f.ui.get_confirm_index(), -1, "a closed dialog keeps its old target");
    // the user goes back to the list; then a rescan removes the row the dialog was once opened for
    f.click_row(0);
    f.ui.set_videos(rows(&["a.mp4", "c.mp4"]));
    f.shot();
    key(&f.win, Key::DownArrow);
    f.shot();
    assert_eq!(f.ui.get_selected_video(), 1, "the list lost the keyboard focus to the Delete button");
    assert!(!f.ui.get_confirm_open());
}

#[test]
fn dialog_is_keyboard_operable_with_default_focus_on_cancel() {
    let f = Fixture::new(true);
    f.ui.set_videos(rows(&["a.mp4", "b.mp4"]));
    let deleted = counter(|cb| f.ui.on_delete_video(move |i, n| cb((i, n.to_string()))));
    let open = |f: &Fixture| {
        f.click_row(1);
        f.click_at(f.ui.get_vid_delete_at());
        assert!(f.ui.get_confirm_open());
        assert!(!f.ui.get_confirm_focused(), "default focus must be Cancel");
    };
    let press = |f: &Fixture, k: slint::SharedString| {
        key(&f.win, k);
        f.shot();
    };
    // Enter on the default button cancels: nothing is deleted
    open(&f);
    press(&f, "\n".into());
    assert!(!f.ui.get_confirm_open());
    assert!(deleted.borrow().is_empty(), "Enter on the default focus deleted the file");
    // Escape cancels
    open(&f);
    press(&f, Key::Escape.into());
    assert!(!f.ui.get_confirm_open() && deleted.borrow().is_empty());
    // Tab moves to the confirm button, Enter activates it
    open(&f);
    press(&f, Key::Tab.into());
    assert!(f.ui.get_confirm_focused() && f.ui.get_confirm_open());
    press(&f, "\n".into());
    assert!(!f.ui.get_confirm_open());
    assert_eq!(*deleted.borrow(), [(1, "b.mp4".to_string())]);
    // Tab twice cycles back to Cancel; Shift+Tab goes the other way; Space activates too
    open(&f);
    press(&f, Key::Tab.into());
    press(&f, Key::Tab.into());
    assert!(!f.ui.get_confirm_focused(), "Tab does not cycle");
    press(&f, Key::Backtab.into());
    assert!(f.ui.get_confirm_focused(), "Shift+Tab does not move to the confirm button");
    press(&f, Key::Backtab.into());
    assert!(!f.ui.get_confirm_focused());
    press(&f, Key::Tab.into());
    press(&f, " ".into());
    assert!(!f.ui.get_confirm_open());
    assert_eq!(deleted.borrow().len(), 2);
    // it starts on Cancel again each time it opens
    open(&f);
    assert!(!f.ui.get_confirm_focused());
}

#[test]
fn images_tab_lists_png_with_open_copy_delete() {
    let f = Fixture::new(true);
    f.ui.set_home_tab(2);
    f.ui.set_videos(rows(&["a.png"]));
    f.shot();
    let copied = counter(|cb| f.ui.on_copy_image(move |i, n| cb((i, n.to_string()))));
    f.click_at(f.ui.get_vid_copy_at()); // nothing selected: no copy
    assert!(copied.borrow().is_empty());
    f.click_row(0);
    f.click_at(f.ui.get_vid_copy_at());
    assert_eq!(*copied.borrow(), [(0, "a.png".to_string())]);
    f.click_at(f.ui.get_vid_delete_at());
    assert!(f.ui.get_confirm_open());
    assert_eq!(f.ui.get_confirm_message().as_str(), r#"Move "a.png" to the Recycle Bin?"#);
    assert!(f.ui.get_vid_play_at().x > 0.0, "Open button is shown");
}

#[test]
fn audios_tab_lists_m4a_with_play_and_transcript_badge_slot() {
    let f = Fixture::new(true);
    f.ui.set_home_tab(3);
    f.ui.set_videos(rows(&["a.m4a"]));
    f.ui.set_selected_details(ModelRc::new(VecModel::from(vec!["Transcript".into()])));
    let played = counter(|cb| f.ui.on_play_video(move |i| cb(i)));
    f.click_row(0);
    f.click_at(f.ui.get_vid_play_at());
    assert_eq!(*played.borrow(), [0]);
    f.shot();
}

#[test]
fn edit_only_on_videos() {
    let f = Fixture::new(true);
    assert!(f.ui.get_vid_edit_shown());
    f.ui.set_home_tab(2);
    f.shot();
    assert!(!f.ui.get_vid_edit_shown());
    f.ui.set_home_tab(3);
    f.shot();
    assert!(!f.ui.get_vid_edit_shown());
}

#[test]
fn delete_flow_per_kind_uses_recycle_bin_and_same_file_name() {
    use recorder::videos_state::{resolve_delete, DeleteError};
    let d = scratch("kinddel");
    for (n, k) in [("a.png", videos::MediaKind::Image), ("a.m4a", videos::MediaKind::Audio)] {
        make(&d, n, 4, Duration::from_secs(1));
        let list = videos::scan_kind(&d, k);
        let none = Default::default();
        assert_eq!(resolve_delete(&list, 0, n, None, &none, false).unwrap().name, n);
        assert_eq!(resolve_delete(&list, 0, "other", None, &none, false), Err(DeleteError::Changed));
    }
    let src = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/ui/videos.rs")).unwrap();
    assert!(src.contains("videos::delete_to_trash"), "every kind deletes through the Recycle Bin");
}

#[test]
fn media_tabs_render_light_dark_two_sizes() {
    for (light, w, h) in [(true, 640, 480), (false, 640, 480), (true, 1280, 720), (false, 1280, 720)] {
        for (tab, names, tag) in [(2, &["holiday.png", "shot_1.png"][..], "images"), (3, &["audio_1.m4a"][..], "audios")] {
            let f = Fixture::sized(light, w, h);
            f.ui.set_home_tab(tab);
            f.ui.set_videos(rows(names));
            f.ui.set_selected_video(0);
            if tab == 3 { f.ui.set_selected_details(ModelRc::new(VecModel::from(vec!["Transcript".into()]))); }
            f.shot().save_png(&format!("media-{tag}-{}-{w}", if light { "light" } else { "dark" }));
        }
    }
}
