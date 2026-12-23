//! Setting up workflows, and getting back to a run that waits for details.

use std::sync::{atomic::Ordering::SeqCst, Arc};

use gpui::{px, size, TestAppContext};
use recorder::app::record::{testkit::TempDir, FinishedKind, FinishedRec};
use recorder::settings::Settings;
use recorder::workflow::{runner::RunState, store::Store, Captions, OpenTarget, Step, StepEntry, Voice, Workflow};

use super::finished::{entries, finished_with, run_state, Fake};
use super::record::pump;
use super::Ui;
use crate::state::{AppState, Page};

fn stored(ui: &mut Ui) -> Store {
    Store::load(&ui.fx.path.with_file_name("workflows.json")).0
}

fn steps(ui: &mut Ui) -> Vec<StepEntry> {
    stored(ui).workflows[0].steps.clone()
}

/// The dialog, opened from the General page, in a window tall enough to show all of it.
fn dialog<'a>(cx: &'a mut TestAppContext, tag: &str, workflows: Vec<Workflow>) -> Ui<'a> {
    let mut ui = Ui::new(cx, tag, Settings::default());
    ui.cx.simulate_resize(size(px(720.), px(1400.)));
    ui.set(|s, _| {
        s.workflows.workflows = workflows;
        s.page = Page::General;
    });
    ui.click("general-workflows");
    ui.at("workflow-dialog");
    ui
}

fn one(steps: Vec<StepEntry>) -> Vec<Workflow> {
    vec![Workflow { id: 1, name: "a".into(), steps }]
}

#[gpui::test]
fn add_and_name_a_workflow(cx: &mut TestAppContext) {
    let mut ui = dialog(cx, "we-add", Vec::new());
    ui.click("workflow-add");
    ui.click("workflow-name");
    ui.cx.simulate_keystrokes("ctrl-a backspace");
    ui.cx.simulate_input("Bug");
    ui.cx.run_until_parked();
    let names: Vec<String> = stored(&mut ui).workflows.into_iter().map(|w| w.name).collect();
    assert_eq!(names, ["Bug"]);
    ui.click("workflow-close");
    assert!(ui.cx.debug_bounds("workflow-dialog").is_none());
}

#[gpui::test]
fn add_move_and_delete_steps(cx: &mut TestAppContext) {
    let unknown = StepEntry::Unknown(serde_json::json!({"type": "write_up"}));
    let mut ui = dialog(cx, "we-steps", one(vec![unknown.clone()]));
    for id in
        ["workflow-add-trim", "workflow-add-transcribe", "workflow-add-title", "workflow-add-shrink", "workflow-add-copy", "workflow-add-open"]
    {
        ui.click(id);
    }
    let added = entries(&[
        Step::TrimIdle { keep_s: 3.0 },
        Step::Transcribe,
        Step::TitleCaptions { intro: true, captions: Captions::Burned },
        Step::Shrink { limit_mb: 10 },
        Step::Copy,
        Step::Open { target: OpenTarget::Folder },
    ]);
    assert_eq!(steps(&mut ui)[0], unknown);
    assert_eq!(steps(&mut ui)[1..], added[..]);
    ui.click("step-down-0");
    assert_eq!(steps(&mut ui)[1], unknown);
    ui.click("step-up-1");
    assert_eq!(steps(&mut ui)[0], unknown);
    ui.click("step-del-1");
    assert_eq!(steps(&mut ui)[1..], added[1..]);
}

#[gpui::test]
fn edit_step_options(cx: &mut TestAppContext) {
    let mut ui = dialog(
        cx,
        "we-options",
        one(entries(&[
            Step::TrimIdle { keep_s: 3.0 },
            Step::Shrink { limit_mb: 10 },
            Step::TitleCaptions { intro: true, captions: Captions::Burned },
            Step::Open { target: OpenTarget::Folder },
        ])),
    );
    let typed = |ui: &mut Ui, id: &'static str, text: &str| {
        ui.click(id);
        ui.cx.simulate_keystrokes("ctrl-a backspace");
        ui.cx.simulate_input(text);
        ui.cx.run_until_parked();
    };
    typed(&mut ui, "step-value-0", "99");
    assert_eq!(steps(&mut ui)[0], StepEntry::Known(Step::TrimIdle { keep_s: 30.0 }));
    typed(&mut ui, "step-value-1", "0");
    assert_eq!(steps(&mut ui)[1], StepEntry::Known(Step::Shrink { limit_mb: 1 }));
    ui.click("step-preset-1-devops");
    assert_eq!(steps(&mut ui)[1], StepEntry::Known(Step::Shrink { limit_mb: 60 }));
    // one label, shown as picked or not: it must not read like an action ("No intro card")
    let width = ui.at("step-intro-2").size.width;
    ui.click("step-intro-2");
    assert_eq!(ui.at("step-intro-2").size.width, width);
    ui.click("step-captions-2");
    ui.click("step-target-3");
    let want = entries(&[
        Step::TitleCaptions { intro: false, captions: Captions::Selectable },
        Step::Open { target: OpenTarget::Editor },
    ]);
    assert_eq!(steps(&mut ui)[2..], want[..]);
}

#[gpui::test]
fn pick_defaults_and_delete_the_workflow(cx: &mut TestAppContext) {
    let mut two = one(Vec::new());
    two.push(Workflow { id: 2, name: "b".into(), steps: Vec::new() });
    let mut ui = dialog(cx, "we-default", two);
    ui.click("workflow-default-screen");
    ui.click("workflow-pick-1");
    ui.click("workflow-default-meeting");
    let s = stored(&mut ui);
    assert_eq!((s.default_screen, s.default_meeting), (Some(1), Some(2)));
    // a second click takes it back
    ui.click("workflow-default-meeting");
    assert_eq!(stored(&mut ui).default_meeting, None);
    ui.click("workflow-pick-0");
    ui.click("workflow-delete");
    let s = stored(&mut ui);
    assert_eq!((s.default_screen, s.workflows.len(), s.workflows[0].id), (None, 1, 2));
}

#[gpui::test]
fn a_failed_save_is_reported(cx: &mut TestAppContext) {
    let mut ui = dialog(cx, "we-fail", Vec::new());
    std::fs::create_dir_all(ui.fx.path.with_file_name("workflows.json")).unwrap();
    ui.set(|s, _| s.status = "".into());
    ui.click("workflow-add");
    assert!(!ui.get(|s| s.status.is_empty()));
}

#[gpui::test]
fn the_card_opens_the_dialog_and_runs_the_picked_workflow(cx: &mut TestAppContext) {
    let fake = Arc::new(Fake::default());
    let runner = fake.clone();
    let setup = move |s: &mut AppState| {
        s.runner = recorder::workflow::runner::Runner::new(runner);
        s.workflows.workflows = vec![
            Workflow { id: 1, name: "a".into(), steps: entries(&[Step::Shrink { limit_mb: 7 }]) },
            Workflow { id: 2, name: "b".into(), steps: entries(&[Step::Transcribe]) },
        ];
    };
    let (mut ui, _path, _out) = finished_with(cx, "we-card", "a.mp4", Settings::default(), setup);
    ui.click("finished-workflow");
    ui.at("workflow-dialog");
    ui.click("workflow-close");
    ui.click("finished-run-1");
    pump(&mut ui, "done", |s| run_state(s) == Some(RunState::Done));
    assert_eq!(fake.calls(), ["Transcribe"]);
}

/// A recording whose run waits for details.
fn waiting<'a>(cx: &'a mut TestAppContext, tag: &str, fake: &Arc<Fake>) -> (Ui<'a>, std::path::PathBuf, TempDir) {
    let step = Step::TitleCaptions { intro: true, captions: Captions::Off };
    let setup = super::finished::with_default(fake, &[step]);
    let (mut ui, path, out) = finished_with(cx, tag, "a.mp4", Settings::default(), setup);
    pump(&mut ui, "details", |s| matches!(run_state(s), Some(RunState::NeedsDetails { .. })));
    (ui, path, out)
}

#[gpui::test]
fn a_dismissed_card_that_waits_for_details_can_be_reopened(cx: &mut TestAppContext) {
    let fake = Arc::new(Fake::default());
    let (mut ui, _path, _out) = waiting(cx, "we-dismissed", &fake);
    assert!(ui.cx.debug_bounds("finished-waiting").is_none());
    ui.click("finished-dismiss");
    assert!(ui.cx.debug_bounds("finished-card").is_none());
    ui.click("finished-waiting-0");
    ui.click("finished-continue");
    pump(&mut ui, "done", |s| run_state(s) == Some(RunState::Done));
    assert!(ui.cx.debug_bounds("finished-waiting").is_none());
}

#[gpui::test]
fn a_replaced_card_that_waits_for_details_can_be_reopened(cx: &mut TestAppContext) {
    let fake = Arc::new(Fake::default());
    fake.hold.store(false, SeqCst);
    let (mut ui, path, _out) = waiting(cx, "we-replaced", &fake);
    let next = path.with_file_name("b.mp4");
    std::fs::write(&next, b"data").unwrap();
    let rec = FinishedRec { path: next, kind: FinishedKind::Game, warning: None };
    ui.set(|s, _| s.show_finished(rec));
    ui.click("finished-waiting-0");
    assert_eq!(ui.get(|s| s.finished.as_ref().map(|c| c.rec.path.clone())), Some(path));
    ui.at("finished-details");
}

#[gpui::test]
fn the_smallest_window_leaves_the_steps_most_of_the_dialog(cx: &mut TestAppContext) {
    let steps = [Step::TrimIdle { keep_s: 3.0 }, Step::Shrink { limit_mb: 10 }, Step::Copy];
    let mut ui = dialog(cx, "we-small", one(entries(&steps)));
    ui.cx.simulate_resize(size(px(320.), px(400.)));
    ui.cx.run_until_parked();
    let (body, close) = (ui.at("workflow-body"), ui.at("workflow-close"));
    assert!(body.size.height >= px(300.), "{body:?}");
    assert!(close.bottom() <= body.top(), "{close:?} {body:?}");
}

#[gpui::test]
fn the_smallest_window_has_a_scrollbar_that_reaches_the_last_step(cx: &mut TestAppContext) {
    let steps = [Step::TrimIdle { keep_s: 3.0 }, Step::Shrink { limit_mb: 10 }, Step::Copy];
    let mut ui = dialog(cx, "we-bar", one(entries(&steps)));
    ui.cx.simulate_resize(size(px(320.), px(400.)));
    ui.cx.run_until_parked();
    let body = ui.at("workflow-body");
    let before = ui.at("workflow-name").origin.y;
    // the foot of the scrollbar's track
    ui.cx.simulate_click(gpui::point(body.right() - px(6.), body.bottom() - px(4.)), Default::default());
    ui.cx.run_until_parked();
    let after = ui.at("workflow-name").origin.y;
    assert!(after < before - px(100.), "{before:?} -> {after:?}");
}

#[gpui::test]
fn narrate_starts_off_and_takes_a_program(cx: &mut TestAppContext) {
    let mut ui = dialog(cx, "we-narrate", one(Vec::new()));
    ui.click("workflow-add-narrate");
    let narrate = |voice, command: &str| entries(&[Step::Narrate { voice, command: command.into() }]);
    assert_eq!(steps(&mut ui), narrate(Voice::Off, ""));
    ui.click("step-voice-0");
    ui.click("step-voice-0");
    ui.click("step-value-0");
    ui.cx.simulate_input("/opt/tts");
    ui.cx.run_until_parked();
    assert_eq!(steps(&mut ui), narrate(Voice::Command, "/opt/tts"));
}
