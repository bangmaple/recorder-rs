//! The finished card: what was just saved and what to do with it next.

use std::{
    cell::Cell,
    path::{Path, PathBuf},
};

use gpui::{
    div, prelude::FluentBuilder as _, px, AnyElement, AppContext as _, ClipboardItem, Context, Div, Entity, FontWeight,
    InteractiveElement, IntoElement, ParentElement, Rgba, SharedString, Styled, Window,
};
use gpui_component::input::{Input, InputState};
use recorder::app::shell_open::open_failed;
use recorder::app::{
    record::{file_name_of, FinishedKind, FinishedRec},
    settings::{index_of, AFTER_RECORDS},
};
use recorder::editor::probe::probe_lenient;
use recorder::app::simple::workflow_kind;
use recorder::i18n::{lang, tr, trf, Lang};
use recorder::settings::{AfterRecord, SimpleMode};
use recorder::videos::{scan_kind, MediaKind, VideoEntry};
use recorder::workflow::{
    plan,
    runner::{Event, RunState, Runner},
    Job, Meta, OpenTarget, Step, StepEntry, Verdict, PRESETS,
};

use crate::{
    modal::{act, button, Look},
    state::AppState,
    theme::Tokens,
};

/// What the user types on the card. The shell keeps it: an input needs a window to be made.
pub struct Fields {
    ticket: Entity<InputState>,
    build: Entity<InputState>,
    note: Entity<InputState>,
    limit: Entity<InputState>,
    /// The language of the placeholders.
    lang: Cell<Lang>,
}

impl Fields {
    pub fn new<T>(window: &mut Window, cx: &mut Context<T>) -> Fields {
        let mut input = |hint: SharedString| cx.new(|cx| InputState::new(window, cx).placeholder(hint));
        Fields {
            ticket: input(tr("Ticket").into_owned().into()),
            build: input(tr("Build").into_owned().into()),
            note: input(tr("Note").into_owned().into()),
            limit: input(tr("MB").into_owned().into()),
            lang: Cell::new(lang()),
        }
    }
}

impl Fields {
    /// The fields outlive a language change: their placeholders follow it.
    pub fn follow_language<T>(&self, window: &mut Window, cx: &mut Context<T>) {
        if self.lang.replace(lang()) == lang() {
            return;
        }
        let fields = [(&self.ticket, "Ticket"), (&self.build, "Build"), (&self.note, "Note"), (&self.limit, "MB")]; // tr
        for (field, hint) in fields {
            field.update(cx, |f, cx| f.set_placeholder(tr(hint).into_owned(), window, cx));
        }
    }

    pub fn note(&self) -> &Entity<InputState> {
        &self.note
    }

    /// The note field shows the note of the card that is up.
    pub fn show_note<T>(&self, note: &str, window: &mut Window, cx: &mut Context<T>) {
        if self.note.read(cx).value() != note {
            let note = note.to_string();
            self.note.update(cx, |f, cx| f.set_value(note, window, cx));
        }
    }
}

pub struct Card {
    pub rec: FinishedRec,
    /// The Simple mode the panel was in when this was saved.
    pub simple: Option<SimpleMode>,
    /// What the user typed about this recording.
    pub meta: Meta,
    /// "More" is open (Simple).
    pub more: bool,
    pub duration_s: Option<f64>,
    pub size_bytes: u64,
    /// The duration is not asked for yet: that needs the context (`with_host`).
    probe_due: bool,
    /// The workflow run on this recording.
    pub run: Option<u64>,
    /// How many jobs that run has.
    jobs: usize,
    /// Its Copy step has filled the clipboard.
    copied: bool,
    /// The size choices under "Shrink to size" are open.
    shrinking: bool,
}

impl Card {
    fn new(rec: FinishedRec, simple: Option<SimpleMode>, size_bytes: u64) -> Card {
        Card {
            rec,
            simple,
            meta: Meta::default(),
            more: false,
            duration_s: None,
            size_bytes,
            probe_due: true,
            run: None,
            jobs: 0,
            copied: false,
            shrinking: false,
        }
    }
}

/// The newest recording in `dir`, video or sound.
pub fn newest_file(dir: &Path) -> Option<VideoEntry> {
    let kinds = [MediaKind::Video, MediaKind::Audio];
    kinds.into_iter().flat_map(|k| scan_kind(dir, k)).max_by_key(|e| e.modified)
}

impl AppState {
    /// A card is up and nothing is in its way.
    pub fn card_shown(&self) -> bool {
        self.finished.is_some() && !self.recording && !self.busy && !self.peek
    }

    /// Takes the card away. The newest recording's is kept for "last recording"; so is one whose run has not
    /// ended, or a title card could never get its details.
    fn park(&mut self) {
        self.parked.extend(self.finished.take());
        let (runner, newest) = (&self.runner, self.newest.as_ref());
        self.parked.retain(|c| {
            let state = c.run.and_then(|id| runner.state(id));
            Some(&c.rec.path) == newest || state.is_some_and(|s| !matches!(s, RunState::Done | RunState::Cancelled))
        });
    }

    /// The card of the newest recording; after a restart, of the newest file in the save folder.
    pub fn open_last(&mut self, cx: &mut Context<Self>) {
        if self.locked() || self.finished.is_some() {
            return;
        }
        let kept = |c: &Card| Some(&c.rec.path) == self.newest.as_ref() && c.rec.path.exists();
        if let Some(i) = self.parked.iter().rposition(kept) {
            return self.unpark(i, cx);
        }
        let dir = self.settings().output_dir;
        let found = cx.background_executor().spawn(async move { newest_file(&dir) });
        cx.spawn(async move |this, cx| {
            let Some(file) = found.await else { return };
            let _ = this.update(cx, |s, cx| {
                if s.finished.is_none() {
                    s.show_file(file, cx);
                }
            });
        })
        .detach();
    }

    /// A card for a file this session did not record: no notification and no workflow.
    fn show_file(&mut self, file: VideoEntry, cx: &mut Context<Self>) {
        let mode = self.store.stash.simple_mode;
        let simple = match (is_audio(&file.path), mode) {
            (true, _) => Some(SimpleMode::Audio),
            (false, SimpleMode::Audio) => None,
            (false, _) => Some(mode),
        };
        self.newest = Some(file.path.clone());
        let rec = FinishedRec { path: file.path, kind: FinishedKind::Screen, warning: None };
        self.finished = Some(Card::new(rec, simple, file.size_bytes));
        cx.notify();
    }

    /// The note field changed.
    pub fn card_note(&mut self, note: String) {
        if let Some(card) = self.finished.as_mut().filter(|c| c.meta.note != note) {
            card.meta.note = note;
            self.push_meta();
        }
    }

    /// The run gets what is typed so far: a step that has not started reads it.
    fn push_meta(&mut self) {
        let Some(card) = self.finished.as_ref() else { return };
        let Some(id) = card.run else { return };
        self.runner.set_meta(id, card.meta.clone());
        // a Copy step that already ran left the old text on the clipboard
        if let Some(Err(e)) = self.runner.copy_text(id).map(|text| (self.sys.copy_text)(&text)) {
            self.put_status(e);
        }
    }

    fn unpark(&mut self, i: usize, cx: &mut Context<Self>) {
        if i < self.parked.len() {
            let card = self.parked.remove(i);
            self.park();
            self.finished = Some(card);
            cx.notify();
        }
    }

    /// Shows the card for `rec`, replacing the last one, and tells the desktop.
    pub fn show_finished(&mut self, rec: FinishedRec) {
        (self.sys.notify)(&tr("Recording saved"), &file_name_of(&rec.path));
        let size_bytes = std::fs::metadata(&rec.path).map_or(0, |m| m.len());
        let simple = self.simple_shown().then_some(self.store.stash.simple_mode);
        let default = match workflow_kind(simple, rec.kind) {
            FinishedKind::Screen => self.workflows.default_screen,
            FinishedKind::Meeting => self.workflows.default_meeting,
            FinishedKind::Game => None,
        };
        let workflow = default.and_then(|id| self.workflows.workflows.iter().find(|w| w.id == id));
        let steps = workflow.map(|w| w.steps.clone());
        self.newest = Some(rec.path.clone());
        self.park();
        self.finished = Some(Card::new(rec, simple, size_bytes));
        if let Some(steps) = steps {
            self.run_workflow(&steps);
        }
    }

    /// Queues `steps` on the newest file of the current card.
    pub fn run_workflow(&mut self, steps: &[StepEntry]) {
        let Some(card) = self.finished.as_mut() else { return };
        let media = card.run.and_then(|id| self.runner.run(id)).map_or(&card.rec.path, |r| &r.media).clone();
        let jobs = plan(steps, is_audio(&media));
        if jobs.is_empty() {
            return;
        }
        // that step writes this file's .srt: the queued automatic transcript would only make a second one
        if jobs.contains(&Job::Transcribe) {
            self.transcriber.forget(&media);
        }
        card.jobs = jobs.len();
        card.copied = false;
        card.shrinking = false;
        card.run = Some(self.runner.enqueue(jobs, media, card.meta.clone()));
    }

    pub fn workflow_event(&mut self, event: Event, cx: &mut Context<Self>) {
        match event {
            Event::Copy(text) => match (self.sys.copy_text)(&text) {
                Ok(()) => {
                    // the event names no run; the text names its file
                    let Some(card) = self.finished.as_mut() else { return };
                    let run = card.run.and_then(|id| self.runner.run(id));
                    card.copied |= run.is_some_and(|r| text.contains(&file_name_of(&r.media)));
                }
                Err(e) => self.set_status(e, cx),
            },
            Event::Open(OpenTarget::Editor, path) => {
                self.open_editor(vec![path], cx);
                // the user asked for this one, so a closed or hidden window comes up
                if self.window.is_none() || self.window_hidden {
                    self.show_requested = true;
                }
            }
            Event::Open(OpenTarget::Player, path) => self.play_path(path, cx),
            Event::Open(OpenTarget::Folder, path) => {
                if let Some(dir) = path.parent() {
                    self.play_path(dir.into(), cx);
                }
            }
            // the tick redraws
            Event::Changed(_) | Event::Finished(_) => {}
        }
    }

    fn on_run(&mut self, cx: &mut Context<Self>, f: fn(&mut Runner, u64)) {
        if let Some(id) = self.finished.as_ref().and_then(|c| c.run) {
            f(&mut self.runner, id);
            cx.notify();
        }
    }

    fn continue_run(&mut self, fields: &[Entity<InputState>; 3], window: &mut Window, cx: &mut Context<Self>) {
        let Some(card) = self.finished.as_mut() else { return };
        let Some(id) = card.run else { return };
        let [ticket, build, note] = fields.each_ref().map(|f| f.read(cx).value().to_string());
        card.meta = Meta { ticket, build, note, ..card.meta.clone() };
        self.runner.confirm(id, card.meta.clone());
        // the next recording is another ticket; the note follows the card (`Fields::show_note`)
        for field in &fields[..2] {
            field.update(cx, |f, cx| f.set_value("", window, cx));
        }
        cx.notify();
    }

    fn shrink_to(&mut self, limit: &Entity<InputState>, cx: &mut Context<Self>) {
        match limit.read(cx).value().trim().parse::<u32>() {
            Ok(limit_mb) if limit_mb > 0 => self.run_workflow(&[StepEntry::Known(Step::Shrink { limit_mb })]),
            _ => self.set_status(tr("Enter a size in MB").into_owned(), cx),
        }
        cx.notify();
    }

    pub fn probe_finished(&mut self, cx: &mut Context<Self>) {
        let Some(card) = self.finished.as_mut().filter(|c| c.probe_due) else { return };
        card.probe_due = false;
        let path = card.rec.path.clone();
        let asked = path.clone();
        let job = cx.background_executor().spawn(async move { probe_lenient(&asked).map(|i| i.duration_s) });
        cx.spawn(async move |this, cx| {
            let Ok(seconds) = job.await else { return };
            let _ = this.update(cx, |s, cx| {
                if let Some(card) = s.finished.as_mut().filter(|c| c.rec.path == path && seconds > 0.) {
                    card.duration_s = Some(seconds);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn play_path(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.open_outside(
            move |play| play(&path).map_err(|code| open_failed(&path.display().to_string(), code)),
            cx,
        );
    }

    /// The upgrade offer is answered once: by taking it, or by dismissing the card that made it.
    fn end_undo_offer(&mut self, cx: &mut Context<Self>) {
        self.store.stash.guide_undo_offer = false;
        if let Err(e) = self.persist() {
            self.set_status(e, cx);
        }
        cx.notify();
    }

    /// A confirmation that leaves with the card.
    fn card_says(&mut self, status: String, cx: &mut Context<Self>) {
        self.set_status(status, cx);
        self.card_said = Some(self.status_gen.now());
    }

    fn dismiss_finished(&mut self, cx: &mut Context<Self>) {
        // nothing newer has been said since
        if self.card_said.take() == Some(self.status_gen.now()) {
            self.put_ready();
        }
        self.park();
        if self.store.stash.guide_undo_offer {
            self.end_undo_offer(cx);
        }
        cx.notify();
    }

    fn open_editor_instead(&mut self, cx: &mut Context<Self>) {
        self.controls.after_record_index = index_of(&AFTER_RECORDS, &AfterRecord::Editor);
        self.end_undo_offer(cx);
    }

    fn transcript(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let srt = path.with_extension("srt");
        // an empty file is a claim of a transcript still being made
        if std::fs::metadata(&srt).is_ok_and(|m| m.len() > 0) {
            self.play_path(srt, cx);
        } else {
            self.transcriber.enqueue(path);
            cx.notify();
        }
    }
}

fn facts(card: &Card) -> String {
    let size = format!("{:.1} {}", card.size_bytes as f64 / 1e6, tr("MB"));
    let Some(s) = card.duration_s.map(|s| s.round() as u64) else { return size };
    let time = match s / 3600 {
        0 => format!("{}:{:02}", s / 60, s % 60),
        h => format!("{h}:{:02}:{:02}", s / 60 % 60, s % 60),
    };
    format!("{time} · {size}")
}

/// What a finished workflow says: the file it made.
pub(crate) fn done_line(media: &Path) -> String {
    trf("Workflow done: {0}", &[&file_name_of(media)])
}

fn is_audio(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("m4a"))
}

fn line(text: impl Into<SharedString>, color: Rgba) -> Div {
    // min_w_0 and max_w_full: a long message wraps inside the card instead of being cut at the window edge
    div().min_w_0().max_w_full().text_size(px(12.)).text_color(color).child(text.into())
}

fn row() -> Div {
    div().flex().flex_wrap().items_center().gap(px(8.))
}

fn field(id: &'static str, width: f32, input: &Entity<InputState>) -> Div {
    div().debug_selector(move || id.into()).w(px(width)).child(Input::new(input))
}

/// The run of the card: where it is, what it needs and what it left out.
fn progress(state: &Entity<AppState>, s: &AppState, card: &Card, fields: &Fields, judged: bool, t: &Tokens) -> Option<Div> {
    let id = card.run?;
    let (run_state, run) = (s.runner.state(id)?, s.runner.run(id)?);
    let on = |label: &'static str, msg: &'static str, look: Look, run: fn(&mut AppState, &mut Window, &mut Context<AppState>)| {
        let state = state.clone();
        let click = act(move |window, cx| state.update(cx, |s, cx| run(s, window, cx)));
        button(label, tr(msg).into_owned(), look, true, None, t, click)
    };
    let cancel = || on("finished-cancel", "Cancel", Look::Outline, |s, _, cx| s.on_run(cx, Runner::cancel)); // tr
    let status = |text: SharedString| line(text, t.foreground).debug_selector(|| "finished-progress".into());
    let say = |msg: &'static str| status(tr(msg).into_owned().into());
    let part = div().flex().flex_col().gap(px(6.));
    let part = match run_state {
        RunState::Queued => part.child(row().child(say("Waiting to start")).child(cancel())), // tr
        RunState::Paused { .. } => part.child(row().child(say("Paused while recording")).child(cancel())), // tr
        RunState::Running { step, progress } => {
            let percent = (progress.clamp(0.0, 1.0) * 100.0).round() as u32;
            let text = trf("Step {0} of {1}: {2}%", &[&(step + 1), &card.jobs, &percent]);
            part.child(row().child(status(text.into())).child(cancel()))
        }
        RunState::NeedsDetails { .. } => part.child(details(state, card, fields, judged, t).child(cancel())),
        RunState::Failed { error, .. } => part.child(
            row()
                .child(line(error.clone(), t.rec).debug_selector(|| "finished-error".into()))
                .child(on("finished-retry", "Retry", Look::Outline, |s, _, cx| s.on_run(cx, Runner::retry))), // tr
        ),
        RunState::Done => part.child(status(done_line(&run.media).into())),
        RunState::Cancelled => part.child(say("Workflow cancelled")), // tr
    };
    Some(
        part.children(run.notes.iter().map(|n| line(n.clone(), t.muted_foreground))).when(card.copied, |d| {
            let text = trf("Copied to the clipboard. Attach {0}.", &[&file_name_of(&run.media)]);
            d.child(line(text, t.foreground).debug_selector(|| "finished-attach".into()))
        }),
    )
}

/// Pass and Fail.
fn verdicts(state: &Entity<AppState>, card: &Card, t: &Tokens) -> [AnyElement; 2] {
    let pick = |id: &'static str, msg: &'static str, verdict: Verdict| {
        let state = state.clone();
        let look = if card.meta.verdict == Some(verdict) { Look::Primary } else { Look::Outline };
        let click = act(move |_, cx| {
            state.update(cx, |s, cx| {
                if let Some(card) = s.finished.as_mut() {
                    // a second click takes it back
                    card.meta.verdict = (card.meta.verdict != Some(verdict)).then_some(verdict);
                    s.push_meta();
                    cx.notify();
                }
            })
        });
        button(id, tr(msg).into_owned(), look, true, None, t, click).into_any_element()
    };
    [pick("finished-pass", "Pass", Verdict::Pass), pick("finished-fail", "Fail", Verdict::Fail)] // tr
}

/// What the title card waits for. A card that is `judged` above already has the result and the note.
fn details(state: &Entity<AppState>, card: &Card, fields: &Fields, judged: bool, t: &Tokens) -> Div {
    let go = {
        let state = state.clone();
        let typed = [fields.ticket.clone(), fields.build.clone(), fields.note.clone()];
        let click = act(move |window, cx| state.update(cx, |s, cx| s.continue_run(&typed, window, cx)));
        button("finished-continue", tr("Continue").into_owned(), Look::Primary, true, None, t, click) // tr
    };
    row()
        .debug_selector(|| "finished-details".into())
        .child(field("finished-ticket", 140., &fields.ticket))
        .child(field("finished-build", 100., &fields.build))
        .when(!judged, |d| d.children(verdicts(state, card, t)).child(field("finished-note", 220., &fields.note)))
        .child(go)
}

/// The presets of the set-up dialog and a limit the user can edit.
fn sizes(state: &Entity<AppState>, fields: &Fields, t: &Tokens) -> Div {
    let ids = ["finished-preset-jira", "finished-preset-devops", "finished-preset-plane"];
    let presets = ids.into_iter().zip(PRESETS).map(|(id, (name, mb))| {
        let limit = fields.limit.clone();
        let click = act(move |window, cx| limit.update(cx, |f, cx| f.set_value(mb.to_string(), window, cx)));
        button(id, format!("{name} {mb} {}", tr("MB")), Look::Outline, true, None, t, click)
    });
    let go = {
        let (state, limit) = (state.clone(), fields.limit.clone());
        let click = act(move |_, cx| state.update(cx, |s, cx| s.shrink_to(&limit, cx)));
        button("finished-shrink-go", tr("Shrink").into_owned(), Look::Primary, true, None, t, click) // tr
    };
    row().children(presets).child(field("finished-limit", 90., &fields.limit)).child(go)
}

/// The user's workflows, to run one on this recording.
fn picks(state: &Entity<AppState>, s: &AppState, free: bool, t: &Tokens) -> Div {
    row().children(s.workflows.workflows.iter().enumerate().map(|(i, w)| {
        let (state, steps) = (state.clone(), w.steps.clone());
        let click = act(move |_, cx| {
            state.update(cx, |s, cx| {
                s.run_workflow(&steps);
                cx.notify();
            })
        });
        let name = if w.name.is_empty() { tr("New workflow").into_owned() } else { w.name.clone() };
        button(format!("finished-run-{i}"), name, Look::Outline, free, None, t, click)
    }))
}

/// Recordings put away while their workflow still needs details.
pub fn waiting(state: &Entity<AppState>, s: &AppState, t: &Tokens) -> Option<Div> {
    if s.recording || s.busy {
        return None;
    }
    let waits = |c: &Card| matches!(c.run.and_then(|id| s.runner.state(id)), Some(RunState::NeedsDetails { .. }));
    let mut buttons = s.parked.iter().enumerate().filter(|(_, c)| waits(c)).peekable();
    buttons.peek()?;
    Some(row().debug_selector(|| "finished-waiting".into()).flex_none().px(px(12.)).py(px(6.)).children(buttons.map(
        |(i, c)| {
            let state = state.clone();
            let click = act(move |_, cx| state.update(cx, |s, cx| s.unpark(i, cx)));
            let text = trf("{0} is waiting for details", &[&file_name_of(&c.rec.path)]);
            button(format!("finished-waiting-{i}"), text, Look::Outline, true, None, t, click)
        },
    )))
}

/// Under the page, or in place of the Simple panel; hidden while the next recording runs and during a peek.
pub fn card(state: &Entity<AppState>, s: &AppState, fields: &Fields, t: &Tokens) -> Option<impl IntoElement> {
    let card = s.finished.as_ref().filter(|_| s.card_shown())?;
    let simple = s.simple_shown();
    // a Test recording is judged on the card; Meeting and Audio read their transcript
    let judged = simple && card.simple == Some(SimpleMode::Test);
    let reads = simple && matches!(card.simple, Some(SimpleMode::Meeting | SimpleMode::Audio));
    let path = card.rec.path.clone();
    let video = !is_audio(&path);
    // the newest output, once there is one
    let made = card.run.and_then(|id| s.runner.run(id)).map_or_else(|| path.clone(), |r| r.media.clone());
    let free = !matches!(
        card.run.and_then(|id| s.runner.state(id)),
        Some(RunState::Queued | RunState::Running { .. } | RunState::Paused { .. } | RunState::NeedsDetails { .. })
    );
    let offer = s.store.stash.guide_undo_offer && s.settings().after_record == AfterRecord::Guide;
    type Run = fn(&mut AppState, &Path, &mut Context<AppState>);
    let on = |file: &Path, id: &'static str, label: SharedString, enabled: bool, run: Run| {
        let (state, path) = (state.clone(), file.to_path_buf());
        button(id, label, Look::Outline, enabled, None, t, act(move |_, cx| state.update(cx, |s, cx| run(s, &path, cx))))
    };
    let action = |id, label, enabled, run| on(&path, id, label, enabled, run);
    let output = |id, label, run| on(&made, id, label, true, run);
    let label = |msg: &'static str| SharedString::from(tr(msg).into_owned());
    let play = output("finished-play", label("Play"), |s, p, cx| s.play_path(p.into(), cx)); // tr
    let folder = action("finished-folder", label("Open folder"), true, |s, p, cx| { // tr
        if let Some(dir) = p.parent() {
            s.play_path(dir.into(), cx);
        }
    });
    let edit = video.then(|| {
        action("finished-edit", label("Edit"), true, |s, p, cx| s.open_editor(vec![p.into()], cx)) // tr
    });
    let shrink = video.then(|| {
        action("finished-shrink", label("Shrink to size"), free, |s, _, cx| { // tr
            if let Some(card) = s.finished.as_mut() {
                card.shrinking = !card.shrinking;
                cx.notify();
            }
        })
    });
    let copy = if simple { label("Copy") } else { label("Copy file") }; // tr
    let copy = output("finished-copy-file", copy, |s, p, cx| match (s.sys.copy_file)(p) {
        Ok(()) => s.card_says(tr("File copied").into_owned(), cx),
        Err(e) => s.set_status(e, cx),
    });
    let copy_path = output("finished-copy-path", label("Copy path"), |s, p, cx| { // tr
        cx.write_to_clipboard(ClipboardItem::new_string(p.display().to_string()));
        s.card_says(tr("Path copied").into_owned(), cx);
    });
    let transcript = action("finished-transcript", label("Transcript"), s.no_whisper.is_empty(), |s, p, cx| { // tr
        s.transcript(p.into(), cx)
    });
    let workflow = action("finished-workflow", label("Set up a workflow"), true, |s, _, cx| s.open_workflows(cx)); // tr
    let dismiss = if simple { label("Done") } else { label("Dismiss") }; // tr
    let dismiss = action("finished-dismiss", dismiss, true, |s, _, cx| s.dismiss_finished(cx));
    let text = label("More"); // tr
    let more = action("finished-more", text, true, |s, _, cx| {
        if let Some(card) = s.finished.as_mut() {
            card.more = !card.more;
            cx.notify();
        }
    });
    let any = |b: Option<_>| b.map(IntoElement::into_any_element);
    let (edit, shrink) = (any(edit), any(shrink));
    let (play, folder, copy) = (play.into_any_element(), folder.into_any_element(), copy.into_any_element());
    let (copy_path, transcript) = (copy_path.into_any_element(), transcript.into_any_element());
    let (workflow, dismiss) = (workflow.into_any_element(), dismiss.into_any_element());
    let (first, rest): (Vec<AnyElement>, Vec<AnyElement>) = if simple {
        let (up, down) = if reads { (Some(transcript), None) } else { (None, Some(transcript)) };
        let first = [Some(play), Some(folder), Some(copy), up, Some(more.into_any_element()), Some(dismiss)];
        let rest = [edit, down, shrink, Some(copy_path), Some(workflow)];
        (first.into_iter().flatten().collect(), rest.into_iter().flatten().filter(|_| card.more).collect())
    } else {
        let all = [Some(play), Some(folder), edit, shrink, Some(copy), Some(copy_path), Some(transcript), Some(workflow), Some(dismiss)];
        (all.into_iter().flatten().collect(), Vec::new())
    };
    Some(
        div()
            .debug_selector(|| "finished-card".into())
            .flex()
            .flex_none()
            .flex_col()
            .gap(px(8.))
            .p(px(12.))
            .bg(t.card)
            .border_t_1()
            .border_color(t.border_hairline_strong)
            .child(
                div()
                    .text_size(px(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(format!("{} · {}", tr("Recording saved"), file_name_of(&card.rec.path))),
            )
            .child(div().text_size(px(12.)).text_color(t.muted_foreground).child(facts(card)))
            .children(card.rec.warning.clone().map(|w| div().text_size(px(12.)).text_color(t.rec).child(w)))
            .child(row().children(first))
            .when(judged, |d| {
                d.child(row().children(verdicts(state, card, t)).child(field("finished-note", 220., &fields.note)))
            })
            .when(!rest.is_empty(), |d| d.child(row().children(rest)))
            .when((!simple || card.more) && !s.workflows.workflows.is_empty(), |d| d.child(picks(state, s, free, t)))
            .when(card.shrinking && free && video, |d| d.child(sizes(state, fields, t)))
            .children(progress(state, s, card, fields, judged, t))
            .children(simple.then(|| crate::simple::panel::status_note(s, t)).flatten())
            .when(offer, |d| {
                d.child(div().flex().child(action(
                    "finished-open-editor-instead",
                    label("Open the editor instead"), // tr
                    true,
                    |s, _, cx| s.open_editor_instead(cx),
                )))
            }),
    )
}
