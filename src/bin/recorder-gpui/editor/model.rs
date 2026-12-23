//! The editor's state inside `AppState` (it outlives a closed window) and the glue between the shared state machines
//! of `recorder::app` and gpui's executor.
#![allow(dead_code)] // the views that read the rest are filled in one by one

use recorder::i18n::{tr, trf};
use std::{
    path::{Path, PathBuf},
    sync::{mpsc, Arc},
    time::Duration,
};

use gpui::{Context, RenderImage, SharedString, Window};
use recorder::app::{
    dialogs::{pick_files_with, prepare_files, spawn_thread, usable_owner, FilesOpener, Spawner},
    editor::{Edit, Editor, Mode, OpenStep},
    export::Export,
    preview::{self, Done, Effects, Pixels, Preview, Work, TICK},
    settings::effective_dir,
};
use recorder::editor::{
    flow::{Real, Steps},
    open::read_clip,
    probe::MediaInfo,
};
use recorder::settings::EncoderPref;

use crate::state::{AppState, Page};

/// What the editor asks the outside world for; tests put fakes here.
pub struct EditorDeps {
    pub spawn: Spawner,
    pub read_clip: fn(&Path) -> Result<MediaInfo, String>,
    pub preview_run: fn(Work) -> Done,
    /// The export's steps, for the encoder picked in Settings.
    pub steps: fn(EncoderPref) -> Arc<dyn Steps + Send + Sync>,
    pub files: FilesOpener,
}

impl Default for EditorDeps {
    fn default() -> Self {
        EditorDeps {
            spawn: spawn_thread,
            read_clip,
            preview_run: preview::run,
            steps: |pref| Arc::new(Real::with_pref(pref)),
            files: |p| p.with_start().pick_files().unwrap_or_default(),
        }
    }
}

pub struct EditorModel {
    pub editor: Editor,
    pub export: Export,
    pub preview: Preview<Arc<RenderImage>>,
    /// The picture the preview pane shows; the pane releases the one it replaces.
    pub image: Option<Arc<RenderImage>>,
    /// The Compare button is held.
    pub compare: bool,
    /// A drag on the timeline is running.
    pub scrubbing: bool,
    /// "Replace the current edit?" is waiting for an answer.
    pub replace_open: bool,
    /// The Add files dialog is up: a second click does nothing.
    pub files_open: bool,
    pub deps: EditorDeps,
    /// The status line written when the running open began.
    opening: Option<SharedString>,
    /// The debounce tick task runs.
    ticking: bool,
}

impl Default for EditorModel {
    fn default() -> Self {
        EditorModel {
            editor: Editor::default(),
            export: Export::default(),
            preview: Preview::new(render_image),
            image: None,
            compare: false,
            scrubbing: false,
            replace_open: false,
            files_open: false,
            deps: EditorDeps::default(),
            opening: None,
            ticking: false,
        }
    }
}

/// gpui wants BGRA.
pub fn render_image(p: &Pixels) -> Arc<RenderImage> {
    let mut bgra = p.rgba.clone();
    bgra.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p.swap(0, 2));
    // `Pixels` always holds width * height * 4 bytes
    let buffer = image::RgbaImage::from_raw(p.width, p.height, bgra).unwrap_or_else(|| image::RgbaImage::new(1, 1));
    Arc::new(RenderImage::new(vec![image::Frame::new(buffer)]))
}

/// Waits for a worker's answer without blocking the UI thread; `then` gets `None` when the worker died.
fn on_reply<T: 'static>(
    reply: mpsc::Receiver<T>,
    cx: &mut Context<AppState>,
    then: impl FnOnce(&mut AppState, Option<T>, &mut Context<AppState>) + 'static,
) {
    cx.spawn(async move |this, cx| loop {
        match reply.try_recv() {
            Err(mpsc::TryRecvError::Empty) => cx.background_executor().timer(Duration::from_millis(50)).await,
            result => {
                let _ = this.update(cx, |this, cx| then(this, result.ok(), cx));
                break;
            }
        }
    })
    .detach();
}

impl AppState {
    /// Opens `paths` in the editor (Edit in Videos, after recording). The page switches when a clip is there.
    pub fn open_editor(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.open_editor_as(paths, false, cx);
    }

    /// An agent's open: the user's Allow already answered "Replace the current edit?", and the agent is told "Opened".
    pub fn open_editor_allowed(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.open_editor_as(paths, true, cx);
    }

    fn open_editor_as(&mut self, paths: Vec<PathBuf>, allowed: bool, cx: &mut Context<Self>) {
        // behind the Simple panel nobody would see it
        self.peek_editor(cx);
        if self.keeps_exported_session(cx) {
            self.page = Page::Editor;
            return;
        }
        match self.ed.editor.open(paths) {
            OpenStep::Selected => {
                self.editor_changed(false, cx);
                self.page = Page::Editor;
            }
            OpenStep::Load(paths) => self.load_clips(paths, Mode::Replace, cx),
            OpenStep::Ask if allowed => self.confirm_replace(cx),
            OpenStep::Ask => self.ed.replace_open = true,
        }
        cx.notify();
    }

    /// An export in progress keeps its session: says so and returns true.
    fn keeps_exported_session(&mut self, cx: &mut Context<Self>) -> bool {
        let exporting = self.ed.export.view.exporting;
        if exporting {
            self.set_status(tr("Wait for the export to finish").into_owned(), cx);
        }
        exporting
    }

    /// "Replace".
    pub fn confirm_replace(&mut self, cx: &mut Context<Self>) {
        self.ed.replace_open = false;
        if self.keeps_exported_session(cx) {
            self.ed.editor.cancel_replace();
            return;
        }
        if let Some(paths) = self.ed.editor.confirm_replace() {
            self.load_clips(paths, Mode::Confirmed, cx);
        }
        cx.notify();
    }

    /// "Keep editing", or Escape.
    pub fn cancel_replace(&mut self, cx: &mut Context<Self>) {
        self.ed.replace_open = false;
        self.ed.editor.cancel_replace();
        cx.notify();
    }

    /// Probes `paths` on a worker and lands them as `mode` says.
    fn load_clips(&mut self, paths: Vec<PathBuf>, mode: Mode, cx: &mut Context<Self>) {
        let Some(probe) = self.ed.editor.begin_probe(paths, mode) else {
            return;
        };
        if let Some(text) = &probe.opening {
            self.set_status(text.clone(), cx);
            self.ed.opening = Some(self.status.clone());
            self.ed.editor.set_opening_gen(1);
        }
        let (send, reply) = mpsc::channel();
        let (read, paths) = (self.ed.deps.read_clip, probe.paths.clone());
        let started = (self.ed.deps.spawn)(Box::new(move || {
            let results: Vec<_> = paths
                .into_iter()
                .map(|p| {
                    let info = read(&p);
                    (p, info)
                })
                .collect();
            let _ = send.send(results);
        }));
        if started.is_err() {
            self.ed.editor.probe_failed(&probe);
            self.set_status(tr("cannot start the probe worker").into_owned(), cx);
            return;
        }
        on_reply(reply, cx, move |this, results, cx| match results {
            // the export began while this probe was out
            Some(_) if mode != Mode::Add && this.keeps_exported_session(cx) => this.ed.editor.probe_failed(&probe),
            Some(results) => this.clips_landed(probe.ticket, results, cx),
            None => this.ed.editor.probe_failed(&probe),
        });
    }

    fn clips_landed(
        &mut self,
        ticket: recorder::editor::open::Ticket,
        results: Vec<(PathBuf, Result<MediaInfo, String>)>,
        cx: &mut Context<Self>,
    ) {
        // the generation of `set_opening_gen(1)` still holds while nothing else was written to the status line
        let status_gen = u64::from(self.ed.opening.as_ref() == Some(&self.status));
        let landed = self.ed.editor.landed(ticket, results, status_gen);
        if landed.stale {
            return;
        }
        for line in landed.status {
            self.set_status(line, cx);
        }
        if landed.ask {
            self.ed.replace_open = true;
        } else {
            if landed.opened {
                // a model may have been added or removed since the last session
                self.downloads.recheck(&self.model_folder);
            }
            self.editor_changed(false, cx);
            if landed.show_page {
                self.page = Page::Editor;
            }
        }
        if landed.clear_opening {
            self.set_status("", cx);
        }
        cx.notify();
    }

    /// Add files: the dialog opens at the output folder, on a worker. The pick joins the session (or starts one).
    /// Editing is allowed while recording, so nothing here checks the recorder.
    pub fn add_clips(&mut self, owner: Option<&Window>, cx: &mut Context<Self>) {
        if self.ed.files_open || self.ed.export.view.exporting {
            return;
        }
        let start = effective_dir(PathBuf::from(&self.controls.out_dir));
        let prepared = prepare_files(owner.filter(|w| usable_owner(*w)), Some(start), true);
        let (send, reply) = mpsc::channel();
        self.ed.files_open = true;
        let started = pick_files_with(self.ed.deps.files, self.ed.deps.spawn, prepared, move |picked| {
            let _ = send.send(picked);
        });
        if let Err(e) = started {
            self.ed.files_open = false;
            self.set_status(trf("Could not open the file dialog: {0}", &[&e]), cx);
            return;
        }
        on_reply(reply, cx, |this, picked, cx| {
            this.ed.files_open = false;
            if let Some(picked) = picked.filter(|p| !p.is_empty()) {
                this.load_clips(picked, Mode::Add, cx);
            }
            cx.notify();
        });
        cx.notify();
    }

    /// A timeline, clip, slider or output change: a refusal goes to the status line. While an export runs the
    /// controller ignores whatever would change the cuts.
    pub fn edit_session(&mut self, edit: Edit, cx: &mut Context<Self>) {
        let exporting = self.ed.export.view.exporting;
        // a stream of positions (a drag, held arrow keys) only loads its frame once it rests
        let drag = !(exporting && edit.locked_by_export())
            && match edit {
                Edit::Seek(_) => self.ed.scrubbing,
                Edit::Step(_) | Edit::Trim(..) => true,
                _ => false,
            };
        if let Err(e) = self.ed.editor.apply(exporting, edit) {
            self.set_status(e, cx);
        }
        self.editor_changed(drag, cx);
    }

    /// The session may have changed: the preview, the export bar and the views follow.
    pub fn editor_changed(&mut self, drag: bool, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        let fx = self.ed.preview.update(self.ed.editor.target(), drag, now);
        self.preview_fx(fx, cx);
        self.ed.export.sync(self.ed.editor.session.as_ref());
        cx.notify();
    }

    /// Carries out what the preview asks for: the picture, the background work and the debounce tick.
    pub fn preview_fx(&mut self, fx: Effects<Arc<RenderImage>>, cx: &mut Context<Self>) {
        if let Some(image) = fx.image {
            self.ed.image = image;
        }
        if fx.close_compare {
            self.ed.compare = false;
        }
        for work in fx.spawn {
            let run = self.ed.deps.preview_run;
            let done = cx.background_executor().spawn(async move { run(work) });
            cx.spawn(async move |this, cx| {
                let done = done.await;
                let _ = this.update(cx, |this, cx| {
                    let fx = this.ed.preview.land(done);
                    this.preview_fx(fx, cx);
                });
            })
            .detach();
        }
        if self.ed.preview.ticking() && !self.ed.ticking {
            self.ed.ticking = true;
            cx.spawn(async move |this, cx| loop {
                cx.background_executor().timer(TICK).await;
                let again = this.update(cx, |this, cx| {
                    let fx = this.ed.preview.tick(cx.background_executor().now());
                    this.preview_fx(fx, cx);
                    this.ed.ticking = this.ed.preview.ticking();
                    this.ed.ticking
                });
                if !matches!(again, Ok(true)) {
                    break;
                }
            })
            .detach();
        }
        cx.notify();
    }
}
