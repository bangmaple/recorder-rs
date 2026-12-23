//! The workflow set-up dialog, over `recorder::workflow::store`. Every change is saved as it is made.

use std::mem::discriminant;

use gpui::{
    div, px, AnyElement, AppContext as _, Context, Div, Entity, FocusHandle,
    InteractiveElement, IntoElement, ParentElement, Render, ScrollHandle, SharedString, StatefulInteractiveElement,
    Styled, Subscription, Window,
};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::scroll::{Scrollbar, ScrollbarMode};
use recorder::i18n::tr;
use recorder::workflow::{store::Store, Captions, OpenTarget, Step, StepEntry, Voice, Workflow, PRESETS};

use crate::{
    modal::{self, act, button, Look},
    state::AppState,
    theme::{self, Tokens},
};

impl AppState {
    pub fn open_workflows(&mut self, cx: &mut Context<Self>) {
        self.editing_workflows = Some(self.workflows.workflows.first().map(|w| w.id));
        cx.notify();
    }

    fn close_workflows(&mut self, cx: &mut Context<Self>) {
        self.editing_workflows = None;
        cx.notify();
    }

    /// The workflow the dialog shows.
    fn edited(&self) -> Option<&Workflow> {
        let id = self.editing_workflows.flatten()?;
        self.workflows.workflows.iter().find(|w| w.id == id)
    }

    fn edit_workflows(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Store)) {
        let before = self.workflows.clone();
        f(&mut self.workflows);
        if self.workflows != before {
            if let Err(e) = self.workflows.save(&self.path.with_file_name("workflows.json")) {
                self.set_status(e, cx);
            }
            cx.notify();
        }
    }

    /// Changes the workflow the dialog shows.
    fn edit_workflow(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Workflow)) {
        let Some(id) = self.editing_workflows.flatten() else { return };
        self.edit_workflows(cx, |s| {
            if let Some(w) = s.workflows.iter_mut().find(|w| w.id == id) {
                f(w);
            }
        });
    }

    fn set_step(&mut self, i: usize, step: Step, cx: &mut Context<Self>) {
        self.edit_workflow(cx, |w| {
            if let Some(entry) = w.steps.get_mut(i) {
                *entry = StepEntry::Known(step);
            }
        });
    }

    fn add_workflow(&mut self, cx: &mut Context<Self>) {
        let id = self.workflows.workflows.iter().map(|w| w.id).max().unwrap_or(0) + 1;
        let name = tr("New workflow").into_owned();
        self.editing_workflows = Some(Some(id));
        self.edit_workflows(cx, |s| s.workflows.push(Workflow { id, name, steps: Vec::new() }));
    }

    fn delete_workflow(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.editing_workflows.flatten() else { return };
        self.editing_workflows = Some(self.workflows.workflows.iter().map(|w| w.id).find(|other| *other != id));
        self.edit_workflows(cx, |s| {
            s.workflows.retain(|w| w.id != id);
            s.default_screen = s.default_screen.filter(|d| *d != id);
            s.default_meeting = s.default_meeting.filter(|d| *d != id);
        });
    }
}

/// The number or program a step is edited by, as its field shows it.
fn value_of(entry: &StepEntry) -> Option<String> {
    match entry {
        StepEntry::Known(Step::TrimIdle { keep_s }) => Some(keep_s.to_string()),
        StepEntry::Known(Step::Shrink { limit_mb }) => Some(limit_mb.to_string()),
        StepEntry::Known(Step::Narrate { command, .. }) => Some(command.clone()),
        _ => None,
    }
}

/// `entry` with what was typed, a number brought into range; `None` while the text is not a number.
fn with_value(entry: &StepEntry, text: &str) -> Option<Step> {
    let text = text.trim();
    match entry {
        StepEntry::Known(Step::TrimIdle { .. }) => {
            let s: f64 = text.parse().ok().filter(|s: &f64| s.is_finite())?;
            // the range `plan` runs
            Some(Step::TrimIdle { keep_s: s.clamp(1.0, 30.0) })
        }
        StepEntry::Known(Step::Shrink { .. }) => Some(Step::Shrink { limit_mb: text.parse::<u32>().ok()?.max(1) }),
        StepEntry::Known(Step::Narrate { voice, .. }) => Some(Step::Narrate { voice: *voice, command: text.into() }),
        _ => None,
    }
}

type Shape = (u32, Vec<std::mem::Discriminant<StepEntry>>, Vec<Option<std::mem::Discriminant<Step>>>);

fn shape(w: &Workflow) -> Shape {
    let kind = |e: &StepEntry| match e {
        StepEntry::Known(step) => Some(discriminant(step)),
        StepEntry::Unknown(_) => None,
    };
    (w.id, w.steps.iter().map(discriminant).collect(), w.steps.iter().map(kind).collect())
}

/// Draws nothing while the dialog is closed.
pub struct WorkflowViews {
    state: Entity<AppState>,
    name: Entity<InputState>,
    /// One field per step that has a number, made for the workflow and step list in `shape`.
    values: Vec<Option<(Entity<InputState>, Subscription)>>,
    shape: Option<Shape>,
    dialog: FocusHandle,
    close: FocusHandle,
    scroll: ScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl WorkflowViews {
    pub fn new(state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Name").into_owned()));
        let subscriptions = vec![
            cx.observe(&state, |_, _, cx| cx.notify()),
            cx.subscribe_in(&name, window, |this: &mut Self, input, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    let name = input.read(cx).value().to_string();
                    this.state.update(cx, |s, cx| s.edit_workflow(cx, |w| w.name = name));
                }
            }),
        ];
        WorkflowViews {
            state,
            name,
            values: Vec::new(),
            shape: None,
            dialog: cx.focus_handle(),
            close: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            _subscriptions: subscriptions,
        }
    }

    /// Makes the fields anew when another workflow or another list of steps is shown.
    fn sync(&mut self, w: Option<&Workflow>, window: &mut Window, cx: &mut Context<Self>) {
        let now = w.map(shape);
        if now == self.shape {
            return;
        }
        if now.as_ref().map(|s| s.0) != self.shape.as_ref().map(|s| s.0) {
            let name = w.map(|w| w.name.clone()).unwrap_or_default();
            self.name.update(cx, |f, cx| f.set_value(name, window, cx));
        }
        self.shape = now;
        let steps = w.map(|w| w.steps.as_slice()).unwrap_or_default();
        self.values = steps
            .iter()
            .enumerate()
            .map(|(i, entry)| {
                let value = value_of(entry)?;
                let input = cx.new(|cx| {
                    let mut input = InputState::new(window, cx);
                    input.set_value(value, window, cx);
                    input
                });
                let sub = cx.subscribe_in(&input, window, move |this: &mut Self, input, event: &InputEvent, window, cx| {
                    let entry = this.state.read(cx).edited().and_then(|w| w.steps.get(i).cloned());
                    let Some(entry) = entry else { return };
                    match event {
                        InputEvent::Change => {
                            if let Some(step) = with_value(&entry, &input.read(cx).value()) {
                                this.state.update(cx, |s, cx| s.set_step(i, step, cx));
                            }
                        }
                        // show what was kept
                        InputEvent::Blur | InputEvent::PressEnter { .. } => {
                            if let Some(value) = value_of(&entry) {
                                input.update(cx, |f, cx| f.set_value(value, window, cx));
                            }
                        }
                        InputEvent::Focus => {}
                    }
                });
                Some((input, sub))
            })
            .collect();
    }

    /// A button that changes the state.
    fn on(
        &self,
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        picked: bool,
        t: &Tokens,
        run: impl Fn(&mut AppState, &mut Context<AppState>) + 'static,
    ) -> impl IntoElement {
        let state = self.state.clone();
        let click = act(move |_, cx| state.update(cx, |s, cx| run(s, cx)));
        button(id, label, if picked { Look::Primary } else { Look::Outline }, true, None, t, click)
    }

    fn step(&self, i: usize, entry: &StepEntry, t: &Tokens) -> Div {
        let label = match entry {
            StepEntry::Known(Step::TrimIdle { .. }) => tr("Trim idle"),
            StepEntry::Known(Step::Transcribe) => tr("Transcribe"),
            StepEntry::Known(Step::TitleCaptions { .. }) => tr("Title and captions"),
            StepEntry::Known(Step::Shrink { .. }) => tr("Shrink to size"),
            StepEntry::Known(Step::Narrate { .. }) => tr("Narrate"),
            StepEntry::Known(Step::Copy) => tr("Copy for tracker"),
            StepEntry::Known(Step::Open { .. }) => tr("Open"),
            StepEntry::Unknown(_) => tr("Unsupported step"),
        };
        let swap = |by: isize| {
            move |s: &mut AppState, cx: &mut Context<AppState>| {
                s.edit_workflow(cx, |w| {
                    if let Some(j) = i.checked_add_signed(by).filter(|j| *j < w.steps.len()) {
                        w.steps.swap(i, j);
                    }
                })
            }
        };
        let head = row()
            .child(div().flex_1().min_w_0().child(format!("{}. {label}", i + 1)))
            .child(self.on(format!("step-up-{i}"), "↑", false, t, swap(-1)))
            .child(self.on(format!("step-down-{i}"), "↓", false, t, swap(1)))
            .child(self.on(format!("step-del-{i}"), "✕", false, t, move |s, cx| {
                s.edit_workflow(cx, |w| {
                    if i < w.steps.len() {
                        w.steps.remove(i);
                    }
                })
            }));
        let field = self.values.get(i).and_then(Option::as_ref).map(|(input, _)| {
            div().debug_selector(move || format!("step-value-{i}")).w(px(90.)).child(Input::new(input))
        });
        let options = match entry {
            StepEntry::Known(Step::TrimIdle { .. }) => {
                Some(row().children(field).child(modal::text(tr("seconds kept").into_owned(), t)))
            }
            StepEntry::Known(Step::Shrink { .. }) => {
                let input = self.values.get(i).and_then(Option::as_ref).map(|(input, _)| input.clone());
                let presets = ["jira", "devops", "plane"].into_iter().zip(PRESETS).map(|(key, (name, mb))| {
                    let (state, input) = (self.state.clone(), input.clone());
                    let click = act(move |window, cx| {
                        state.update(cx, |s, cx| s.set_step(i, Step::Shrink { limit_mb: mb }, cx));
                        if let Some(input) = &input {
                            input.update(cx, |f, cx| f.set_value(mb.to_string(), window, cx));
                        }
                    });
                    let label = format!("{name} {mb} {}", tr("MB"));
                    button(format!("step-preset-{i}-{key}"), label, Look::Outline, true, None, t, click)
                });
                Some(row().children(field).child(modal::text(tr("MB").into_owned(), t)).children(presets))
            }
            StepEntry::Known(Step::TitleCaptions { intro, captions }) => {
                let (intro, captions) = (*intro, *captions);
                let (words, next) = match captions {
                    Captions::Off => (tr("No captions"), Captions::Burned),
                    Captions::Burned => (tr("Burned-in captions"), Captions::Selectable),
                    Captions::Selectable => (tr("Selectable captions"), Captions::Off),
                };
                Some(
                    row()
                        .child(self.on(format!("step-intro-{i}"), tr("Intro card").into_owned(), intro, t, move |s, cx| {
                            s.set_step(i, Step::TitleCaptions { intro: !intro, captions }, cx)
                        }))
                        .child(self.on(format!("step-captions-{i}"), words.into_owned(), false, t, move |s, cx| {
                            s.set_step(i, Step::TitleCaptions { intro, captions: next }, cx)
                        })),
                )
            }
            StepEntry::Known(Step::Narrate { voice, command }) => {
                let (words, next) = match voice {
                    Voice::Off => (tr("No narration"), Voice::System),
                    Voice::System => (tr("System voice"), Voice::Command),
                    Voice::Command => (tr("External command"), Voice::Off),
                };
                let command = command.clone();
                let cycle = self.on(format!("step-voice-{i}"), words.into_owned(), false, t, move |s, cx| {
                    s.set_step(i, Step::Narrate { voice: next, command: command.clone() }, cx)
                });
                let program = (*voice == Voice::Command).then(|| {
                    let hint = tr("Program: reads the text on stdin, writes the WAV file named as its argument");
                    div().flex().flex_col().gap(px(4.)).children(field.map(|f| f.w(px(320.)))).child(modal::text(hint.into_owned(), t))
                });
                Some(div().flex().flex_col().gap(px(6.)).child(row().child(cycle)).children(program))
            }
            StepEntry::Known(Step::Open { target }) => {
                let (words, next) = match target {
                    OpenTarget::Folder => (tr("Open folder"), OpenTarget::Editor),
                    OpenTarget::Editor => (tr("Open in editor"), OpenTarget::Player),
                    OpenTarget::Player => (tr("Play in default player"), OpenTarget::Folder),
                };
                let cycle = self.on(format!("step-target-{i}"), words.into_owned(), false, t, move |s, cx| {
                    s.set_step(i, Step::Open { target: next }, cx)
                });
                Some(row().child(cycle))
            }
            _ => None,
        };
        div().flex().flex_col().gap(px(6.)).child(head).children(options)
    }

    fn body(&self, store: &Store, shown: Option<&Workflow>, t: &Tokens) -> Div {
        let id = shown.map(|w| w.id);
        let picks = store.workflows.iter().enumerate().map(|(i, w)| {
            let pick = w.id;
            let name = if w.name.is_empty() { tr("New workflow").into_owned() } else { w.name.clone() };
            self.on(format!("workflow-pick-{i}"), name, id == Some(pick), t, move |s, cx| {
                s.editing_workflows = Some(Some(pick));
                cx.notify();
            })
        });
        let add = self.on("workflow-add", tr("Add workflow").into_owned(), false, t, AppState::add_workflow);
        let body = div().flex().flex_col().gap(px(12.)).child(row().children(picks).child(add));
        let Some(w) = shown else { return body };
        let kinds = [
            ("workflow-add-trim", tr("Trim idle"), Step::TrimIdle { keep_s: 3.0 }),
            ("workflow-add-transcribe", tr("Transcribe"), Step::Transcribe),
            ("workflow-add-title", tr("Title and captions"), Step::TitleCaptions { intro: true, captions: Captions::Burned }),
            ("workflow-add-shrink", tr("Shrink to size"), Step::Shrink { limit_mb: PRESETS[0].1 }),
            ("workflow-add-narrate", tr("Narrate"), Step::Narrate { voice: Voice::Off, command: String::new() }),
            ("workflow-add-copy", tr("Copy for tracker"), Step::Copy),
            ("workflow-add-open", tr("Open"), Step::Open { target: OpenTarget::Folder }),
        ];
        let adds = kinds.into_iter().map(|(key, label, step)| {
            self.on(key, format!("+ {label}"), false, t, move |s, cx| {
                let step = step.clone();
                s.edit_workflow(cx, |w| w.steps.push(StepEntry::Known(step)))
            })
        });
        let wid = w.id;
        let screen = self.on(
            "workflow-default-screen",
            tr("Default for screen recordings").into_owned(),
            store.default_screen == Some(wid),
            t,
            move |s, cx| s.edit_workflows(cx, |s| s.default_screen = (s.default_screen != Some(wid)).then_some(wid)),
        );
        let meeting = self.on(
            "workflow-default-meeting",
            tr("Default for meetings").into_owned(),
            store.default_meeting == Some(wid),
            t,
            move |s, cx| s.edit_workflows(cx, |s| s.default_meeting = (s.default_meeting != Some(wid)).then_some(wid)),
        );
        body.child(div().debug_selector(|| "workflow-name".into()).child(Input::new(&self.name)))
            .children(w.steps.iter().enumerate().map(|(i, e)| self.step(i, e, t)))
            .child(row().children(adds))
            .child(row().child(screen).child(meeting))
            .child(row().child(self.on("workflow-delete", tr("Delete").into_owned(), false, t, AppState::delete_workflow)))
    }
}

fn row() -> Div {
    div().flex().flex_wrap().items_center().gap(px(8.))
}

impl Render for WorkflowViews {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.state.read(cx).editing_workflows.is_none() {
            self.shape = None;
            self.values.clear();
            self.scroll = ScrollHandle::new();
            return div().into_any_element();
        }
        let t = theme::current(cx);
        let shown = self.state.read(cx).edited().cloned();
        // opening: the language may have changed since the field was made
        if self.shape.is_none() {
            self.name.update(cx, |name, cx| name.set_placeholder(tr("Name").into_owned(), window, cx));
        }
        self.sync(shown.as_ref(), window, cx);
        let store = self.state.read(cx).workflows.clone();
        let close = {
            let state = self.state.clone();
            act(move |_, cx| state.update(cx, |s, cx| s.close_workflows(cx)))
        };
        let card = div()
            .flex()
            .flex_col()
            .min_h_0()
            .gap(px(12.))
            // Close sits by the title: a row of its own left the smallest window little room for the steps
            .child(div().flex().items_center().justify_between().child(modal::title(tr("Workflows").into_owned())).child(button(
                "workflow-close",
                tr("Close").into_owned(),
                Look::Primary,
                true,
                Some(&self.close),
                &t,
                close.clone(),
            )))
            // the bar is always shown: the small window cannot hold the steps, and a fading bar does not say so
            .child(
                div()
                    .relative()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .id("workflow-body")
                            .debug_selector(|| "workflow-body".into())
                            .min_h_0()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .pr(px(16.))
                            .child(self.body(&store, shown.as_ref(), &t)),
                    )
                    .child(Scrollbar::vertical(&self.scroll).mode(ScrollbarMode::Always)),
            );
        let element: AnyElement = modal::modal("workflow-dialog", &self.dialog, card, close, &t);
        if !self.state.read(cx).agents.consent.is_open() {
            modal::keep_focus(&self.dialog, &self.close, window, cx);
        }
        element
    }
}
