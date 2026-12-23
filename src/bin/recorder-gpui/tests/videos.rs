//! The media tabs and the delete dialog, over a temporary folder; nothing goes to the real Recycle Bin.

use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

use gpui::TestAppContext;
use recorder::settings::Settings;

use super::Ui;
use crate::{state::Page, videos::RESCAN};

fn folder(files: &[&str]) -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!("recorder-gpui-{}-media{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for f in files {
        if f.ends_with(".png") {
            image::RgbaImage::from_pixel(4, 2, image::Rgba([1, 2, 3, 255])).save(dir.join(f)).unwrap();
        } else {
            std::fs::write(dir.join(f), f.as_bytes()).unwrap();
        }
    }
    dir
}

fn remove(p: &Path) -> Result<(), String> {
    std::fs::remove_file(p).map_err(|e| e.to_string())
}

fn media<'a>(cx: &'a mut TestAppContext, tag: &str, dir: &Path, tab: &'static str) -> Ui<'a> {
    let mut ui = Ui::new(cx, tag, Settings { output_dir: dir.into(), ..Settings::default() });
    let state = ui.fx.state.clone();
    ui.cx.update(|_, cx| crate::videos::start(&state, cx));
    ui.set(|s, _| s.videos.delete = remove);
    ui.click(tab);
    ui
}

fn names(ui: &mut Ui) -> Vec<String> {
    ui.get(|s| s.videos.lib.entries.iter().map(|e| e.name.clone()).collect())
}

fn selected(ui: &mut Ui) -> Option<String> {
    ui.get(|s| s.videos.lib.selected.as_ref().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()))
}

fn wait(ui: &mut Ui) {
    ui.cx.executor().advance_clock(RESCAN);
    ui.cx.run_until_parked();
}

#[gpui::test]
fn lists_the_kind_of_its_tab_and_sorts(cx: &mut TestAppContext) {
    let dir = folder(&["b.mp4", "a.mp4", "x.png"]);
    let mut ui = media(cx, "media-sort", &dir, "tab-1");
    ui.click("sort-name");
    assert_eq!(names(&mut ui), ["a.mp4", "b.mp4"]);
    ui.at("media-row-1");
    ui.click("tab-2");
    assert_eq!(names(&mut ui), ["x.png"]);
    ui.click("tab-3");
    assert!(names(&mut ui).is_empty());
    ui.at("media-empty");
}

#[gpui::test]
fn delete_needs_confirm_and_refuses_the_recording_and_busy(cx: &mut TestAppContext) {
    let dir = folder(&["a.mp4"]);
    let mut ui = media(cx, "media-delete", &dir, "tab-1");
    ui.click("media-row-0");
    ui.set(|s, _| s.videos.lib.active = Some(dir.join("a.mp4")));
    ui.click("media-delete");
    assert!(ui.get(|s| s.videos.confirm.is_none()));
    ui.set(|s, _| (s.videos.lib.active, s.busy) = (None, true));
    ui.click("media-delete");
    assert!(ui.get(|s| s.videos.confirm.is_none()));
    ui.set(|s, _| s.busy = false);
    ui.click("media-delete");
    assert!(ui.get(|s| s.videos.confirm.is_some()));
    assert!(dir.join("a.mp4").exists(), "nothing goes before the confirm");
    ui.click("delete-ok");
    assert!(!dir.join("a.mp4").exists());
    assert!(names(&mut ui).is_empty());
}

#[gpui::test]
fn dialog_follows_its_file_and_closes_when_it_vanishes(cx: &mut TestAppContext) {
    let dir = folder(&["b.mp4"]);
    let mut ui = media(cx, "media-follow", &dir, "tab-1");
    ui.click("sort-name");
    ui.click("media-row-0");
    ui.click("media-delete");
    std::fs::write(dir.join("a.mp4"), "a").unwrap();
    wait(&mut ui);
    assert_eq!(ui.get(|s| s.videos.confirm.clone()), Some((1, "b.mp4".into())));
    std::fs::remove_file(dir.join("b.mp4")).unwrap();
    wait(&mut ui);
    assert_eq!(ui.get(|s| s.videos.confirm.clone()), None);
}

#[gpui::test]
fn dialog_starts_on_cancel_swallows_keys_and_gives_focus_back(cx: &mut TestAppContext) {
    let dir = folder(&["a.mp4", "b.mp4"]);
    let mut ui = media(cx, "media-keys", &dir, "tab-1");
    ui.click("sort-name");
    ui.click("media-row-0");
    ui.press("delete");
    assert!(ui.get(|s| s.videos.confirm.is_some()));
    // arrows stay in the dialog
    ui.press("down up");
    assert_eq!(selected(&mut ui).as_deref(), Some("a.mp4"));
    ui.press("enter");
    assert!(ui.get(|s| s.videos.confirm.is_none()));
    assert!(dir.join("a.mp4").exists(), "Enter on the default button cancels");
    let focused = ui.fx.state.clone();
    assert!(ui.cx.update(|window, cx| focused.read(cx).videos.delete_focus.is_focused(window)));
    ui.press("enter");
    assert!(ui.get(|s| s.videos.confirm.is_some()), "Delete has the focus again");
    ui.press("escape");
    assert!(ui.get(|s| s.videos.confirm.is_none()));
    ui.press("enter tab");
    ui.press("tab enter");
    assert!(ui.get(|s| s.videos.confirm.is_none()));
    assert!(dir.join("a.mp4").exists());
}

#[gpui::test]
fn keys_move_the_selection(cx: &mut TestAppContext) {
    let many: Vec<String> = (10..50).map(|i| format!("{i}.mp4")).collect();
    let dir = folder(&many.iter().map(String::as_str).collect::<Vec<_>>());
    let mut ui = media(cx, "media-arrows", &dir, "tab-1");
    ui.click("sort-name");
    ui.click("media-row-0");
    ui.press("down down up");
    assert_eq!(selected(&mut ui).as_deref(), Some("11.mp4"));
    ui.press("end");
    assert_eq!(selected(&mut ui).as_deref(), Some("49.mp4"));
    ui.at("media-row-39");
    assert!(ui.cx.debug_bounds("media-row-0").is_none(), "scrolled to the end");
    ui.press("home");
    assert_eq!(selected(&mut ui).as_deref(), Some("10.mp4"));
}

#[gpui::test]
fn images_copy_and_show_a_preview(cx: &mut TestAppContext) {
    let dir = folder(&["a.png"]);
    let mut ui = media(cx, "media-copy", &dir, "tab-2");
    ui.click("media-copy");
    assert_ne!(ui.get(|s| s.status.clone()), "Image copied");
    ui.click("media-row-0");
    ui.at("media-preview");
    ui.click("media-copy");
    assert_eq!(ui.get(|s| s.status.clone()), "Image copied");
}

#[gpui::test]
fn audios_show_the_transcript_badge(cx: &mut TestAppContext) {
    let dir = folder(&["a.m4a", "a.srt"]);
    let mut ui = media(cx, "media-audio", &dir, "tab-3");
    ui.click("media-row-0");
    assert_eq!(ui.get(|s| s.videos.details.clone()), ["Transcript"]);
}

#[gpui::test]
fn rescans_only_while_the_tab_is_shown(cx: &mut TestAppContext) {
    let dir = folder(&[]);
    let mut ui = media(cx, "media-timer", &dir, "tab-2");
    std::fs::write(dir.join("shot.png"), "x").unwrap();
    wait(&mut ui);
    assert_eq!(names(&mut ui), ["shot.png"]);
    ui.set(|s, _| s.page = Page::General);
    std::fs::write(dir.join("late.png"), "x").unwrap();
    wait(&mut ui);
    assert_eq!(names(&mut ui), ["shot.png"]);
    ui.set(|s, _| s.page = Page::Home);
    assert_eq!(names(&mut ui).len(), 2);
}

#[gpui::test]
fn a_long_name_stays_inside_the_list(cx: &mut TestAppContext) {
    let long = format!("{}.mp4", "n".repeat(200));
    let dir = folder(&[&long]);
    let mut ui = media(cx, "media-long", &dir, "tab-1");
    assert!(ui.at("media-row-0").right() <= ui.at("media-list").right());
}

#[gpui::test]
fn tab_stays_in_the_delete_dialog_over_a_meeting_prompt(cx: &mut TestAppContext) {
    let dir = folder(&["a.mp4"]);
    let mut ui = media(cx, "media-tab", &dir, "tab-1");
    ui.click("media-row-0");
    ui.click("media-delete");
    ui.set(|s, _| s.meetings.prompt = Some(recorder::meeting::MeetingApp::Teams));
    let before = ui.cx.update(|window, cx| window.focused(cx));
    ui.press("tab");
    assert!(ui.cx.update(|window, cx| window.focused(cx)) != before, "Tab was taken by the prompt");
}

#[gpui::test]
fn the_image_preview_never_covers_the_buttons(cx: &mut TestAppContext) {
    let dir = folder(&[]);
    image::RgbaImage::new(1920, 1200).save(dir.join("x.png")).unwrap();
    let mut ui = media(cx, "media-small", &dir, "tab-2");
    ui.click("media-row-0");
    wait(&mut ui);
    for (w, h) in [(720., 520.), (640., 480.)] {
        ui.cx.simulate_resize(gpui::size(gpui::px(w), gpui::px(h)));
        ui.cx.run_until_parked();
        let (list, preview, copy) = (ui.at("media-list"), ui.at("media-preview"), ui.at("media-copy"));
        assert!(preview.top() >= list.bottom(), "{w}x{h}: list {list:?}, preview {preview:?}");
        let image = ui.at("media-image");
        assert!(image.top() >= preview.top() && image.bottom() <= preview.bottom(), "{w}x{h}: image {image:?}, box {preview:?}");
        assert!(preview.bottom() <= copy.top(), "{w}x{h}: preview {preview:?}, copy {copy:?}");
    }
}

#[gpui::test]
fn a_double_click_opens_the_video_once(cx: &mut TestAppContext) {
    static PLAYED: AtomicUsize = AtomicUsize::new(0);
    let dir = folder(&["a.mp4"]);
    let mut ui = media(cx, "media-double", &dir, "tab-1");
    ui.set(|s, _| s.sys.play = |_| {
        PLAYED.fetch_add(1, Ordering::SeqCst);
        Ok(())
    });
    ui.click("media-row-0");
    assert_eq!(PLAYED.load(Ordering::SeqCst), 0, "one click only selects");
    let position = ui.at("media-row-0").center();
    ui.cx.simulate_event(gpui::MouseDownEvent { position, button: gpui::MouseButton::Left, click_count: 2, ..Default::default() });
    ui.cx.simulate_event(gpui::MouseUpEvent { position, button: gpui::MouseButton::Left, click_count: 2, ..Default::default() });
    ui.cx.run_until_parked();
    assert_eq!(PLAYED.load(Ordering::SeqCst), 1);
}
