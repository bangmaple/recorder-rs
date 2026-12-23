//! The finished card: what appears, and what its buttons reach.

use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering::SeqCst},
        Arc, Mutex,
    },
    time::{Duration, SystemTime},
};

use gpui::{px, size, TestAppContext};
use recorder::app::record::{testkit::TempDir, FinishedKind, FinishedRec};
use recorder::editor::probe::MediaInfo;
use recorder::settings::{AfterRecord, Settings, SimpleMode, UiMode};
use recorder::transcript::{self, Transcriber};
use recorder::workflow::{
    runner::{Event, Exec, Run, RunState, Runner},
    Captions, Job, Meta, OpenTarget, Step, StepEntry, Verdict, Workflow,
};

use super::record::{pump, rec_ui};
use super::Ui;
use crate::{
    host::with_host,
    lifecycle,
    state::{AppState, Page},
};

const ACTIONS: [&str; 9] = [
    "finished-play",
    "finished-folder",
    "finished-edit",
    "finished-shrink",
    "finished-copy-file",
    "finished-copy-path",
    "finished-transcript",
    "finished-workflow",
    "finished-dismiss",
];

thread_local! {
    static SEEN: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

fn saw(line: String) {
    SEEN.with(|s| s.borrow_mut().push(line));
}

fn seen() -> Vec<String> {
    SEEN.with(|s| std::mem::take(&mut *s.borrow_mut()))
}

/// The shell after a recording saved as `name` has landed.
fn finished<'a>(cx: &'a mut TestAppContext, tag: &str, name: &str, settings: Settings) -> (Ui<'a>, PathBuf, TempDir) {
    finished_with(cx, tag, name, settings, |_| {})
}

/// `setup` runs before the recording lands.
pub(super) fn finished_with<'a>(
    cx: &'a mut TestAppContext,
    tag: &str,
    name: &str,
    settings: Settings,
    setup: impl FnOnce(&mut AppState),
) -> (Ui<'a>, PathBuf, TempDir) {
    let (mut ui, _counts, out) = rec_ui(cx, tag, settings);
    ui.set(|s, _| {
        s.sys.notify = |title, body| saw(format!("notify {title} {body}"));
        s.sys.play = |p: &Path| {
            saw(format!("play {}", p.display()));
            Ok(())
        };
        s.sys.copy_file = |p| {
            saw(format!("file {}", p.display()));
            Ok(())
        };
        s.sys.copy_text = |t| {
            saw(format!("text {t}"));
            Ok(())
        };
        s.no_whisper = "";
        setup(s);
    });
    seen();
    let path = out.0.join(name);
    std::fs::write(&path, b"data").unwrap();
    let state = ui.fx.state.clone();
    let landed = path.clone();
    ui.cx.update(|_, cx| with_host(&state, cx, |h, c| c.finish_stop_for_test(h, landed, None, false, None)));
    pump(&mut ui, "card", |s| s.finished.is_some());
    (ui, path, out)
}

#[gpui::test]
fn finished_card_shows_and_notifies(cx: &mut TestAppContext) {
    let (mut ui, _path, _out) = finished(cx, "card", "a.mp4", Settings::default());
    for id in ACTIONS {
        ui.at(id);
    }
    assert!(ui.cx.debug_bounds("finished-open-editor-instead").is_none());
    assert_eq!(seen(), ["notify Recording saved a.mp4"]);
    assert_eq!(ui.cx.update(|_, cx| cx.windows().len()), 1);
    assert_eq!(ui.get(|s| s.finished.as_ref().map(|c| c.size_bytes)), Some(4));
    // out of the way while the next one records
    ui.set(|s, _| s.recording = true);
    ui.cx.run_until_parked();
    assert!(ui.cx.debug_bounds("finished-card").is_none());
}

#[gpui::test]
fn card_actions_reach_the_file(cx: &mut TestAppContext) {
    let (mut ui, path, out) = finished(cx, "card-acts", "a.mp4", Settings::default());
    let srt = path.with_extension("srt");
    std::fs::write(&srt, b"1").unwrap();
    seen();
    for id in ["finished-play", "finished-folder", "finished-transcript", "finished-copy-file"] {
        ui.click(id);
    }
    let shown = |p: &Path| p.display().to_string();
    assert_eq!(
        seen(),
        [
            format!("play {}", shown(&path)),
            format!("play {}", shown(&out.0)),
            format!("play {}", shown(&srt)),
            format!("file {}", shown(&path)),
        ]
    );
    ui.click("finished-copy-path");
    let text = ui.cx.update(|_, cx| cx.read_from_clipboard().and_then(|c| c.text()));
    assert_eq!(text, Some(shown(&path)));
    ui.click("finished-dismiss");
    assert!(ui.get(|s| s.finished.is_none()));
    assert!(ui.cx.debug_bounds("finished-card").is_none());
}

#[gpui::test]
fn audio_card_has_no_video_actions(cx: &mut TestAppContext) {
    let (mut ui, _path, _out) = finished(cx, "card-audio", "a.m4a", Settings::default());
    ui.at("finished-play");
    assert!(ui.cx.debug_bounds("finished-edit").is_none());
    assert!(ui.cx.debug_bounds("finished-shrink").is_none());
}

#[gpui::test]
fn upgrade_offer_restores_the_editor(cx: &mut TestAppContext) {
    let settings = Settings { guide_undo_offer: true, ..Settings::default() };
    let (mut ui, _path, _out) = finished(cx, "card-undo", "a.mp4", settings);
    ui.click("finished-open-editor-instead");
    let saved = ui.saved();
    assert_eq!((saved.after_record, saved.guide_undo_offer), (AfterRecord::Editor, false));
    assert!(ui.cx.debug_bounds("finished-open-editor-instead").is_none());
}

#[gpui::test]
fn dismissing_the_card_ends_the_upgrade_offer(cx: &mut TestAppContext) {
    let settings = Settings { guide_undo_offer: true, ..Settings::default() };
    let (mut ui, _path, _out) = finished(cx, "card-undo-no", "a.mp4", settings);
    ui.click("finished-dismiss");
    let saved = ui.saved();
    assert_eq!((saved.after_record, saved.guide_undo_offer), (AfterRecord::Guide, false));
}

/// Stands in for ffmpeg and whisper: it waits while `hold` is set and names what it "made".
#[derive(Default)]
pub(super) struct Fake {
    calls: Mutex<Vec<String>>,
    pub(super) hold: AtomicBool,
    fail: AtomicBool,
    cancelled: AtomicBool,
}

impl Fake {
    fn held() -> Arc<Fake> {
        let f = Fake::default();
        f.hold.store(true, SeqCst);
        Arc::new(f)
    }

    pub(super) fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn wait(&self, cancel: &AtomicBool) -> Result<(), String> {
        while self.hold.load(SeqCst) && !cancel.load(SeqCst) {
            std::thread::sleep(Duration::from_millis(2));
        }
        if cancel.load(SeqCst) {
            self.cancelled.store(true, SeqCst);
            return Err("cancelled".into());
        }
        Ok(())
    }
}

impl Exec for Fake {
    fn exec(&self, job: &Job, mut run: Run, cancel: &AtomicBool, progress: &mut dyn FnMut(f64)) -> Result<Run, String> {
        self.calls.lock().unwrap().push(format!("{job:?}"));
        progress(0.5);
        self.wait(cancel)?;
        if self.fail.load(SeqCst) {
            return Err("Cannot fit in 1 MB: the smallest possible size is about 2 MB".into());
        }
        if matches!(job, Job::Encode { .. }) {
            run.media = run.media.with_file_name("out.mp4");
        }
        Ok(run)
    }

    fn probe(&self, _media: &Path) -> Result<MediaInfo, String> {
        Ok(info())
    }
}

fn info() -> MediaInfo {
    MediaInfo {
        duration_s: 65.0,
        width: 64,
        height: 64,
        fps: 30.0,
        fps_num: 30,
        fps_den: 1,
        pix_fmt: "yuv420p".into(),
        vcodec: "h264".into(),
        acodec: Some("aac".into()),
        bit_rate: None,
        size_bytes: 1_000_000,
    }
}

impl transcript::Deps for Fake {
    fn model(&self) -> Option<(PathBuf, String)> {
        Some(("m.bin".into(), "en".into()))
    }
    fn probe(&self, _v: &Path) -> Result<MediaInfo, String> {
        Ok(info())
    }
    fn claim_srt(&self, v: &Path) -> Result<PathBuf, String> {
        Ok(v.with_extension("srt"))
    }
    fn transcribe(&self, _v: &Path, _m: &Path, _l: &str, _g: bool, _s: &Path, cancel: &AtomicBool) -> Result<(), String> {
        self.calls.lock().unwrap().push("auto".into());
        self.wait(cancel)
    }
}

pub(super) fn entries(steps: &[Step]) -> Vec<StepEntry> {
    steps.iter().cloned().map(StepEntry::Known).collect()
}

/// `fake` does the work and `steps` is the default for screen recordings and, with a title card, for meetings.
pub(super) fn with_default(fake: &Arc<Fake>, steps: &[Step]) -> impl FnOnce(&mut AppState) {
    let (fake, screen) = (fake.clone(), entries(steps));
    move |s| {
        s.runner = Runner::new(fake);
        let meeting = entries(&[Step::Transcribe]);
        s.workflows.workflows =
            vec![Workflow { id: 1, name: "a".into(), steps: screen }, Workflow { id: 2, name: "b".into(), steps: meeting }];
        s.workflows.default_screen = Some(1);
        s.workflows.default_meeting = Some(2);
    }
}

pub(super) fn run_state(s: &AppState) -> Option<RunState> {
    s.runner.state(s.finished.as_ref()?.run?).cloned()
}

fn ticks(ui: &mut Ui) {
    for _ in 0..3 {
        ui.cx.executor().advance_clock(Duration::from_millis(600));
        ui.cx.run_until_parked();
    }
}

const SHRINK: Step = Step::Shrink { limit_mb: 7 };

#[gpui::test]
fn default_screen_workflow_starts_by_itself(cx: &mut TestAppContext) {
    let fake = Arc::new(Fake::default());
    let (mut ui, path, _out) = finished_with(cx, "wf-default", "a.mp4", Settings::default(), with_default(&fake, &[SHRINK]));
    pump(&mut ui, "done", |s| run_state(s) == Some(RunState::Done));
    assert_eq!(fake.calls(), ["Encode { limit_mb: Some(7), title: None }"]);
    let mut land = |kind| {
        let rec = FinishedRec { path: path.clone(), kind, warning: None };
        ui.set(|s, _| s.show_finished(rec));
        ticks(&mut ui);
        ui.get(|s| s.finished.as_ref().and_then(|c| c.run))
    };
    assert_eq!(land(FinishedKind::Game), None);
    assert!(land(FinishedKind::Meeting).is_some());
    assert_eq!(fake.calls().last().map(String::as_str), Some("Transcribe"));
    // agent recordings never reach the card at all (`app::record`)
}

#[gpui::test]
fn card_shows_progress_cancel_retry(cx: &mut TestAppContext) {
    let fake = Fake::held();
    let (mut ui, _path, _out) = finished_with(cx, "wf-progress", "a.mp4", Settings::default(), with_default(&fake, &[SHRINK]));
    pump(&mut ui, "half", |s| run_state(s) == Some(RunState::Running { step: 0, progress: 0.5 }));
    ui.at("finished-progress");
    ui.click("finished-cancel");
    pump(&mut ui, "cancelled", |s| !s.runner.busy() && run_state(s) == Some(RunState::Cancelled));
    assert!(ui.cx.debug_bounds("finished-cancel").is_none());

    fake.hold.store(false, SeqCst);
    fake.fail.store(true, SeqCst);
    ui.set(|s, _| s.run_workflow(&entries(&[SHRINK])));
    pump(&mut ui, "failed", |s| matches!(run_state(s), Some(RunState::Failed { .. })));
    ui.at("finished-error");
    fake.fail.store(false, SeqCst);
    ui.click("finished-retry");
    pump(&mut ui, "retried", |s| run_state(s) == Some(RunState::Done));
}

#[gpui::test]
fn details_form_then_continue(cx: &mut TestAppContext) {
    let fake = Arc::new(Fake::default());
    let step = Step::TitleCaptions { intro: true, captions: Captions::Off };
    let (mut ui, _path, _out) = finished_with(cx, "wf-details", "a.mp4", Settings::default(), with_default(&fake, &[step]));
    pump(&mut ui, "details", |s| matches!(run_state(s), Some(RunState::NeedsDetails { .. })));
    ui.at("finished-details");
    for (field, text) in [("finished-ticket", "AB-1"), ("finished-build", "42"), ("finished-note", "slow")] {
        ui.click(field);
        ui.cx.simulate_input(text);
    }
    ui.click("finished-fail");
    assert!(fake.calls().is_empty());
    ui.click("finished-continue");
    pump(&mut ui, "done", |s| run_state(s) == Some(RunState::Done));
    let meta = ui.get(|s| s.finished.as_ref().and_then(|c| s.runner.run(c.run?)).map(|r| r.meta.clone()));
    let want = Meta { ticket: "AB-1".into(), build: "42".into(), verdict: Some(Verdict::Fail), note: "slow".into() };
    assert_eq!(meta, Some(want));
    assert!(ui.cx.debug_bounds("finished-details").is_none());
}

#[gpui::test]
fn shrink_button_offers_presets_and_an_editable_limit(cx: &mut TestAppContext) {
    let fake = Arc::new(Fake::default());
    let runner = fake.clone();
    let setup = move |s: &mut AppState| s.runner = Runner::new(runner);
    let (mut ui, _path, _out) = finished_with(cx, "wf-shrink", "a.mp4", Settings::default(), setup);
    assert!(ui.cx.debug_bounds("finished-limit").is_none());
    ui.click("finished-shrink");
    for id in ["finished-preset-jira", "finished-preset-devops", "finished-preset-plane"] {
        ui.at(id);
    }
    ui.click("finished-preset-devops");
    ui.click("finished-limit");
    // 60 from the preset, then typed over
    ui.cx.simulate_keystrokes("end backspace");
    ui.cx.simulate_input("5");
    ui.click("finished-shrink-go");
    pump(&mut ui, "done", |s| run_state(s) == Some(RunState::Done));
    assert_eq!(fake.calls(), ["Encode { limit_mb: Some(65), title: None }"]);
}

#[gpui::test]
fn copy_step_fills_clipboard_and_keeps_the_file_to_attach(cx: &mut TestAppContext) {
    let fake = Arc::new(Fake::default());
    let steps = [SHRINK, Step::Copy, Step::Open { target: OpenTarget::Folder }];
    let (mut ui, _path, out) = finished_with(cx, "wf-copy", "a.mp4", Settings::default(), with_default(&fake, &steps));
    pump(&mut ui, "done", |s| run_state(s) == Some(RunState::Done));
    ui.cx.run_until_parked();
    let lines = seen();
    assert!(lines.iter().any(|l| l.starts_with("text **a**") && l.contains("out.mp4")), "{lines:?}");
    assert!(lines.contains(&format!("play {}", out.0.display())), "{lines:?}");
    ui.at("finished-attach");
    // the card's file actions now mean the output
    ui.click("finished-copy-file");
    ui.click("finished-play");
    let made = out.0.join("out.mp4").display().to_string();
    assert_eq!(seen(), [format!("file {made}"), format!("play {made}")]);
}

#[gpui::test]
fn quit_cancels_the_run(cx: &mut TestAppContext) {
    let fake = Fake::held();
    let (mut ui, _path, _out) = finished_with(cx, "wf-quit", "a.mp4", Settings::default(), with_default(&fake, &[SHRINK]));
    pump(&mut ui, "started", |_| fake.calls().len() == 1);
    let state = ui.fx.state.clone();
    ui.cx.update(|_, cx| lifecycle::on_quit(&state, cx));
    // joined, not only told
    assert!(fake.cancelled.load(SeqCst));
    assert_eq!(ui.get(run_state), Some(RunState::Cancelled));
}

#[gpui::test]
fn a_workflow_waits_for_a_running_transcript(cx: &mut TestAppContext) {
    let (whisper, fake) = (Fake::held(), Arc::new(Fake::default()));
    let (deps, runner) = (whisper.clone(), fake.clone());
    let setup = move |s: &mut AppState| {
        s.transcriber = Transcriber::new(deps);
        s.runner = Runner::new(runner);
    };
    let settings = Settings { auto_transcript: true, ..Settings::default() };
    let (mut ui, _path, _out) = finished_with(cx, "wf-wait", "a.mp4", settings, setup);
    pump(&mut ui, "auto", |s| s.transcriber.is_running());
    // its .srt is half written now
    ui.set(|s, _| s.run_workflow(&entries(&[Step::Transcribe])));
    ticks(&mut ui);
    assert!(fake.calls().is_empty());
    whisper.hold.store(false, SeqCst);
    pump(&mut ui, "done", |s| run_state(s) == Some(RunState::Done));
    assert_eq!(fake.calls(), ["Transcribe"]);
}

fn auto_queue_after(cx: &mut TestAppContext, tag: &str, step: Step) -> (usize, bool) {
    let (whisper, fake) = (Fake::held(), Fake::held());
    let (deps, workflow) = (whisper.clone(), with_default(&fake, &[step]));
    let setup = move |s: &mut AppState| {
        s.transcriber = Transcriber::new(deps);
        workflow(s);
    };
    let settings = Settings { auto_transcript: true, ..Settings::default() };
    let (mut ui, _path, _out) = finished_with(cx, tag, "a.mp4", settings, setup);
    ticks(&mut ui);
    let queue = ui.get(|s| (s.transcriber.queued(), s.transcriber.is_running()));
    ui.set(|s, _| {
        s.runner.cancel_all();
        s.transcriber.cancel_all();
    });
    queue
}

#[gpui::test]
fn a_workflow_transcript_replaces_the_queued_auto_one(cx: &mut TestAppContext) {
    assert_eq!(auto_queue_after(cx, "wf-drop", Step::Transcribe), (0, false));
}

#[gpui::test]
fn no_transcript_starts_beside_a_workflow(cx: &mut TestAppContext) {
    assert_eq!(auto_queue_after(cx, "wf-hold", SHRINK), (1, false));
}

/// The Simple panel at its own size, in `mode`, with a recording saved as `name` on the card.
fn simple_card<'a>(
    cx: &'a mut TestAppContext,
    tag: &str,
    name: &str,
    mode: SimpleMode,
    setup: impl FnOnce(&mut AppState),
) -> (Ui<'a>, PathBuf, TempDir) {
    let (mut ui, path, out) = finished_with(cx, tag, name, Settings::default(), |s| {
        s.store.stash.ui_mode = UiMode::Simple;
        s.store.stash.simple_mode = mode;
        setup(s);
    });
    resize(&mut ui, 360., 440.);
    (ui, path, out)
}

fn resize(ui: &mut Ui, w: f32, h: f32) {
    ui.cx.simulate_resize(size(px(w), px(h)));
    ui.cx.run_until_parked();
}

fn drawn(ui: &mut Ui, id: &'static str) -> bool {
    ui.cx.debug_bounds(id).is_some()
}

const MORE: [&str; 5] =
    ["finished-edit", "finished-transcript", "finished-shrink", "finished-copy-path", "finished-workflow"];

#[gpui::test]
fn simple_card_shows_play_folder_copy_done(cx: &mut TestAppContext) {
    let (mut ui, _path, _out) = simple_card(cx, "sc-card", "a.mp4", SimpleMode::Test, |_| {});
    for id in ["finished-play", "finished-folder", "finished-copy-file", "finished-dismiss", "finished-more"] {
        ui.at(id);
    }
    assert!(!drawn(&mut ui, "simple-panel"), "the card has the window");
    for id in MORE {
        assert!(!drawn(&mut ui, id), "{id} is behind More");
    }
    ui.click("finished-more");
    for id in MORE {
        ui.at(id);
    }
    ui.click("finished-dismiss");
    assert!(drawn(&mut ui, "simple-panel") && !drawn(&mut ui, "finished-card"));
}

#[gpui::test]
fn edit_peeks_the_editor_and_returns(cx: &mut TestAppContext) {
    let (mut ui, _path, _out) = simple_card(cx, "sc-edit", "a.mp4", SimpleMode::Test, |_| {});
    ui.click("finished-more");
    ui.click("finished-edit");
    assert!(ui.get(|s| s.peek && s.showing(Page::Editor)));
    assert!(drawn(&mut ui, "back-to-simple") && !drawn(&mut ui, "finished-card"));
    resize(&mut ui, 720., 520.);
    ui.click("back-to-simple");
    resize(&mut ui, 360., 440.);
    assert!(drawn(&mut ui, "finished-card"));
    assert_eq!(ui.saved().ui_mode, UiMode::Simple);
}

#[gpui::test]
fn an_open_in_editor_request_peeks_too(cx: &mut TestAppContext) {
    let (mut ui, path, _out) = simple_card(cx, "sc-open", "a.mp4", SimpleMode::Test, |_| {});
    ui.set(|s, cx| s.workflow_event(Event::Open(OpenTarget::Editor, path), cx));
    assert!(ui.get(|s| s.peek && !s.simple_shown()));
}

#[gpui::test]
fn test_card_keeps_pass_fail_and_note(cx: &mut TestAppContext) {
    let fake = Arc::new(Fake::default());
    let step = Step::TitleCaptions { intro: true, captions: Captions::Off };
    let steps = with_default(&fake, &[step, Step::Copy]);
    let (mut ui, _path, _out) = simple_card(cx, "sc-test", "a.mp4", SimpleMode::Test, steps);
    pump(&mut ui, "details", |s| matches!(run_state(s), Some(RunState::NeedsDetails { .. })));
    let meta = |s: &AppState| s.finished.as_ref().and_then(|c| s.runner.run(c.run?)).map(|r| r.meta.clone()).unwrap();
    ui.click("finished-pass");
    ui.click("finished-fail");
    ui.click("finished-note");
    ui.cx.simulate_input("slow");
    ui.cx.run_until_parked();
    let got = ui.get(meta);
    assert_eq!((got.verdict, got.note.as_str()), (Some(Verdict::Fail), "slow"));
    // the details form shares the pick and the note
    ui.click("finished-ticket");
    ui.cx.simulate_input("AB-1");
    let before = seen();
    assert!(!before.iter().any(|l| l.starts_with("text ")), "nothing is copied before the step ran: {before:?}");
    ui.click("finished-continue");
    pump(&mut ui, "done", |s| run_state(s) == Some(RunState::Done));
    ui.cx.run_until_parked();
    let want = Meta { ticket: "AB-1".into(), build: String::new(), verdict: Some(Verdict::Fail), note: "slow".into() };
    assert_eq!(ui.get(meta), want);
    let lines = seen();
    assert!(lines.iter().any(|l| l.starts_with("text **AB-1**") && l.contains("slow")), "{lines:?}");
    // a later pick still reaches the run, and the text already on the clipboard
    ui.click("finished-pass");
    assert_eq!(ui.get(meta).verdict, Some(Verdict::Pass));
    let lines = seen();
    assert!(lines.iter().any(|l| l.starts_with("text **AB-1**") && l.contains("Pass") && !l.contains("Fail")), "{lines:?}");
}

#[gpui::test]
fn meeting_and_audio_cards_read_transcript_and_use_the_meeting_default(cx: &mut TestAppContext) {
    for (mode, name) in [(SimpleMode::Meeting, "a.mp4"), (SimpleMode::Audio, "a.m4a")] {
        let fake = Arc::new(Fake::default());
        let steps = with_default(&fake, &[SHRINK]);
        let (mut ui, _path, _out) = simple_card(cx, "sc-meet", name, mode, steps);
        pump(&mut ui, "done", |s| run_state(s) == Some(RunState::Done));
        assert_eq!(fake.calls(), ["Transcribe"], "{mode:?}");
        ui.at("finished-transcript");
        assert!(!drawn(&mut ui, "finished-pass") && !drawn(&mut ui, "finished-note"));
    }
}

#[gpui::test]
fn last_shot_reopens_the_card(cx: &mut TestAppContext) {
    let (mut ui, path, _out) = simple_card(cx, "sc-last", "a.mp4", SimpleMode::Test, |_| {});
    ui.click("finished-pass");
    ui.click("finished-note");
    ui.cx.simulate_input("ok");
    ui.click("finished-dismiss");
    seen();
    ui.click("simple-last");
    assert_eq!(ui.get(|s| s.finished.as_ref().map(|c| (c.rec.path.clone(), c.meta.verdict, c.meta.note.clone()))),
        Some((path, Some(Verdict::Pass), "ok".to_string())));
    ui.at("finished-card");
    assert!(seen().is_empty(), "no second notification");
}

#[gpui::test]
fn after_restart_it_is_the_newest_file(cx: &mut TestAppContext) {
    let out = TempDir::new("sc-restart");
    let settings = Settings { output_dir: out.0.clone(), ..Settings::default() };
    cx.executor().allow_parking();
    let mut ui = Ui::saved_as(cx, "sc-restart", Some(settings));
    resize(&mut ui, 360., 440.);
    ui.set(|s, _| s.sys.notify = |title, _| saw(title.into()));
    seen();
    // nothing in the folder yet
    ui.click("simple-last");
    assert!(ui.get(|s| s.finished.is_none() && !s.simple_has_last));
    let file = |name: &str, age: u64| {
        let f = std::fs::File::create(out.0.join(name)).unwrap();
        f.set_modified(SystemTime::now() - Duration::from_secs(age)).unwrap();
    };
    file("old.mp4", 60);
    file("new.m4a", 30);
    file("half.part.mp4", 0);
    // the panel looks again when it is drawn anew
    ui.set(|s, _| s.peek = true);
    ui.set(|s, _| s.peek = false);
    pump(&mut ui, "found", |s| s.simple_has_last);
    ui.click("simple-last");
    pump(&mut ui, "card", |s| s.finished.is_some());
    assert_eq!(ui.get(|s| s.finished.as_ref().map(|c| c.rec.path.clone())), Some(out.0.join("new.m4a")));
    ui.at("finished-card");
    assert!(seen().is_empty());
}

#[gpui::test]
fn the_card_scrolls_at_320_by_400(cx: &mut TestAppContext) {
    let fake = Arc::new(Fake::default());
    let step = Step::TitleCaptions { intro: true, captions: Captions::Off };
    let steps = with_default(&fake, &[step]);
    let (mut ui, _path, _out) = simple_card(cx, "sc-small", "a.mp4", SimpleMode::Test, steps);
    pump(&mut ui, "details", |s| matches!(run_state(s), Some(RunState::NeedsDetails { .. })));
    resize(&mut ui, 320., 400.);
    ui.click("finished-more");
    let done = ui.at("finished-dismiss");
    assert!(done.bottom() <= px(400.) && done.right() <= px(320.), "{done:?}");
    // the end of the card is reached by scrolling
    assert!(ui.at("finished-continue").bottom() > px(400.), "the card is taller than the window");
    let middle = gpui::point(px(160.), px(200.));
    ui.cx.simulate_event(gpui::ScrollEvent {
        position: middle,
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-2000.))),
        ..Default::default()
    });
    ui.cx.run_until_parked();
    assert!(ui.at("finished-continue").bottom() <= px(400.));
    ui.click("finished-continue");
    ui.cx.simulate_event(gpui::ScrollEvent {
        position: middle,
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(2000.))),
        ..Default::default()
    });
    ui.cx.run_until_parked();
    ui.click("finished-dismiss");
    assert!(ui.get(|s| s.finished.is_none()));
}

#[gpui::test]
fn a_long_run_error_wraps_inside_the_card(cx: &mut TestAppContext) {
    let fake = Fake::held();
    fake.hold.store(false, SeqCst);
    fake.fail.store(true, SeqCst);
    let (mut ui, _path, _out) = finished_with(cx, "wf-long-error", "a.mp4", Settings::default(), with_default(&fake, &[SHRINK]));
    resize(&mut ui, 320., 400.);
    pump(&mut ui, "failed", |s| matches!(run_state(s), Some(RunState::Failed { .. })));
    let error = ui.at("finished-error");
    assert!(error.right() <= px(320.), "{error:?}");
}

#[gpui::test]
fn the_copy_confirmation_leaves_with_the_card(cx: &mut TestAppContext) {
    let (mut ui, _path, _out) = finished(cx, "copy-done", "a.mp4", Settings::default());
    ui.click("finished-copy-file");
    assert_eq!(ui.get(|s| s.status.to_string()), "File copied");
    ui.click("finished-dismiss");
    assert_ne!(ui.get(|s| s.status.to_string()), "File copied");
}

#[test]
fn a_finished_workflow_names_the_file_it_made() {
    assert_eq!(crate::finished::done_line(Path::new("/v/a_small.mp4")), "Workflow done: a_small.mp4");
}
