//! The transcript model section, with a fake downloader and a temporary model folder.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use gpui::TestAppContext;
use recorder::app::models::ModelView;
use recorder::editor::subtitles::{self, ModelChoice};
use recorder::settings::Settings;

use super::Ui;
use crate::state::AppState;

impl Ui<'_> {
    fn view(&mut self) -> ModelView {
        self.get(|s| s.downloads.view(s.model(), s.no_whisper))
    }

    fn model_file(&mut self) -> PathBuf {
        self.get(|s| s.model_folder.join(s.model().file_name()))
    }

    fn put_model(&mut self) {
        let file = self.model_file();
        std::fs::create_dir_all(file.parent().expect("folder")).expect("folder");
        // a sparse file of the pinned size is what counts as downloaded
        let bytes = self.get(|s| s.model().bytes());
        std::fs::File::create(file)
            .and_then(|f| f.set_len(bytes))
            .expect("model");
    }

    /// Real time for the worker, test time for the loop that reads its reports.
    fn wait(&mut self, what: &str, done: fn(&AppState) -> bool) {
        let start = Instant::now();
        while !self.get(done) {
            assert!(start.elapsed() < Duration::from_secs(10), "never: {what}");
            std::thread::sleep(Duration::from_millis(5));
            self.cx.executor().advance_clock(Duration::from_millis(60));
            self.cx.run_until_parked();
        }
    }
}

fn section<'a>(cx: &'a mut TestAppContext, tag: &str) -> Ui<'a> {
    let mut ui = Ui::new(cx, tag, Settings::default());
    ui.click("nav-General");
    // the section is below the fold of a 720x520 window
    ui.cx.simulate_resize(gpui::size(gpui::px(720.), gpui::px(1000.)));
    ui.cx.run_until_parked();
    ui
}

#[gpui::test]
fn model_section_under_auto_transcript_shows_size_and_state(cx: &mut TestAppContext) {
    let mut ui = section(cx, "size");
    assert!(ui.at("model-section").top() > ui.at("auto-transcript").bottom());
    ui.at("model-status");
    let view = ui.view();
    assert_eq!(view.state, 0);
    assert!(!view.status.is_empty());
    assert!(recorder::app::models::model_items()[0].1.contains("MiB"));
}

static CALLS: AtomicUsize = AtomicUsize::new(0);

#[gpui::test]
fn download_only_on_click(cx: &mut TestAppContext) {
    let mut ui = section(cx, "click");
    ui.set(|s, _| {
        s.downloader = |m, _, _| {
            CALLS.fetch_add(1, Ordering::SeqCst);
            Err(format!("no {}", m.name()))
        }
    });
    ui.set(|s, cx| s.edit(cx, |c| c.transcript_model_index = 2));
    ui.set(|s, _| s.recording = true);
    ui.click("download");
    assert_eq!(
        CALLS.load(Ordering::SeqCst),
        0,
        "picking or a locked click must not download"
    );
    ui.set(|s, _| s.recording = false);
    ui.click("download");
    ui.wait("the failure", |s| s.downloads.job().is_none());
    assert_eq!(CALLS.load(Ordering::SeqCst), 1);
    assert_eq!(ui.view().state, 3, "the failure is shown");
}

#[gpui::test]
fn delete_model_removes_file_and_state(cx: &mut TestAppContext) {
    let mut ui = section(cx, "delete");
    ui.put_model();
    ui.set(|s, cx| s.edit(cx, |c| c.auto_transcript = !c.auto_transcript));
    assert_eq!(ui.view().state, 2);
    ui.set(|s, _| s.busy = true);
    ui.click("delete");
    assert!(ui.model_file().exists(), "locked");
    ui.set(|s, _| s.busy = false);
    ui.click("delete");
    assert!(!ui.model_file().exists());
    assert_eq!(ui.view().state, 0);
}

#[gpui::test]
fn model_row_greyed_without_whisper(cx: &mut TestAppContext) {
    let mut ui = section(cx, "nowhisper");
    ui.set(|s, _| s.no_whisper = subtitles::NO_WHISPER);
    let view = ui.view();
    assert_eq!(view.model_lock, subtitles::NO_WHISPER);
    ui.click("download");
    assert!(ui.get(|s| s.downloads.job().is_none()));
}

#[gpui::test]
fn switching_the_model_refreshes_the_status_from_the_disk(cx: &mut TestAppContext) {
    let mut ui = section(cx, "switching");
    ui.set(|s, cx| s.edit(cx, |c| c.transcript_model_index = 1));
    ui.put_model();
    assert_eq!(ui.view().state, 0, "not looked at yet");
    ui.set(|s, cx| s.edit(cx, |c| c.transcript_model_index = 0));
    ui.set(|s, cx| s.edit(cx, |c| c.transcript_model_index = 1));
    assert_eq!(ui.view().state, 2);
    assert_eq!(ui.saved().transcript_model, ModelChoice::BaseEn);
    ui.at("language-lock");
}

static RELEASE: AtomicBool = AtomicBool::new(false);
static REPORTED: AtomicUsize = AtomicUsize::new(0);

#[gpui::test]
fn progress_is_throttled_shown_and_cleared(cx: &mut TestAppContext) {
    let mut ui = section(cx, "progress");
    ui.set(|s, _| {
        s.downloader = |m, _, progress| {
            // the first report passes, the second is within the throttle window
            progress(m.bytes().div_ceil(2));
            progress(m.bytes() / 4 * 3);
            REPORTED.fetch_add(1, Ordering::SeqCst);
            while !RELEASE.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(PathBuf::new())
        }
    });
    ui.click("download");
    assert_eq!(ui.view().state, 1);
    ui.wait("progress", |s| {
        REPORTED.load(Ordering::SeqCst) == 1 && s.downloads.view(s.model(), "").status.contains("50 %")
    });
    RELEASE.store(true, Ordering::SeqCst);
    ui.wait("the end", |s| s.downloads.job().is_none());
    assert!(!ui.view().status.contains('%'));
}

#[gpui::test]
fn quitting_cancels_a_running_download(cx: &mut TestAppContext) {
    let mut ui = section(cx, "quitting");
    ui.set(|s, _| {
        s.downloader = |_, cancel, _| {
            while !cancel.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err("cancelled".into())
        }
    });
    ui.click("download");
    let (cancel, working) = ui.get(|s| s.downloads.job()).expect("running");
    ui.set(|s, _| s.shutdown_around(|_| {}));
    assert!(cancel.load(Ordering::SeqCst) && !working.load(Ordering::SeqCst));
}
