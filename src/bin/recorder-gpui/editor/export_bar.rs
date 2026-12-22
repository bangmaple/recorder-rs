//! The export bar at the bottom of `ui/pages/editor.slint`, and what it does: start, cancel, "Show in Videos", and
//! stopping the editor's jobs when the app quits.

use std::{
    path::PathBuf,
    sync::{atomic::AtomicBool, mpsc, Arc},
    time::Duration,
};

use gpui::{
    div, prelude::FluentBuilder as _, px, relative, Context, Entity, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Render, SharedString, StatefulInteractiveElement as _, Styled, Window,
};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    tooltip::Tooltip,
    Disableable, Sizable,
};
use recorder::app::{
    export::{self, Gate, Post, Update, CLOSE_WAIT},
    settings::effective_dir,
};

use crate::{
    assets::Icon,
    state::{AppState, Page},
    theme,
    widgets::hinted,
};

/// The export's and the model download's `(cancel flag, still working flag)`.
type Jobs = Vec<(Arc<AtomicBool>, Arc<AtomicBool>)>;

impl AppState {
    /// Export was pressed (see `Export::start`). The worker's messages are applied on the UI thread.
    pub fn start_export(&mut self, cx: &mut Context<Self>) {
        if self.ed.export.view.exporting {
            return;
        }
        // the folder may have changed since it was last looked at (a model deleted or added)
        self.downloads.recheck(&self.model_folder);
        let gate = Gate {
            update_blocked: None,
            recording: self.recording,
            agent_busy: false,
        };
        // where the export goes when the folder of the original refuses new files: the Videos folder
        let videos = effective_dir(PathBuf::from(&self.controls.out_dir));
        let steps = (self.ed.deps.steps)(self.encoder_pref());
        let (send, updates) = mpsc::channel();
        let post: Post = Arc::new(move |update| {
            let _ = send.send(update);
        });
        let refresh = self.ed.export.start(
            gate,
            self.ed.editor.session.as_ref(),
            self.model_folder.clone(),
            videos,
            steps,
            self.ed.deps.spawn,
            post,
        );
        if refresh {
            self.editor_changed(false, cx);
        }
        cx.spawn(async move |this, cx| loop {
            let update = match updates.try_recv() {
                Err(mpsc::TryRecvError::Disconnected) => break,
                Err(mpsc::TryRecvError::Empty) => {
                    cx.background_executor().timer(Duration::from_millis(50)).await;
                    continue;
                }
                Ok(update) => update,
            };
            if this.update(cx, |this, cx| this.on_export_update(update, cx)).is_err() {
                break;
            }
        })
        .detach();
        cx.notify();
    }

    pub fn on_export_update(&mut self, update: Update, cx: &mut Context<Self>) {
        let finished = matches!(update, Update::Finished(_));
        if let Some(text) = self.ed.export.apply(update) {
            self.set_status(text, cx);
            self.list_videos(None); // the new file is in the list
        }
        if finished {
            self.editor_changed(false, cx);
        }
        cx.notify();
    }

    pub fn cancel_export(&mut self, cx: &mut Context<Self>) {
        self.ed.export.cancel();
        cx.notify();
    }

    /// "Show in Videos": the Videos page, listed again, with the exported file selected.
    pub fn reveal_export(&mut self, cx: &mut Context<Self>) {
        let Some(video) = self.ed.export.last_video().map(|v| v.to_path_buf()) else {
            return;
        };
        self.page = Page::Home;
        self.home_tab = 1;
        self.list_videos(Some(video.clone()));
        // the file lands next to its source: that may be outside the folder the Videos page lists
        let folder = effective_dir(PathBuf::from(&self.controls.out_dir));
        if let Some(dir) = video.parent().filter(|d| *d != folder) {
            self.set_status(
                format!("Saved in {}, which is not the Videos folder", dir.display()),
                cx,
            );
        }
        cx.notify();
    }

    /// Lists the Videos page again, selecting a file (`None`: keep the selection). Empty until that page exists.
    pub fn list_videos(&mut self, _select: Option<PathBuf>) {}

    /// What closing the app has to stop.
    pub fn editor_jobs(&self) -> Jobs {
        self.ed.export.job().into_iter().collect()
    }

    /// Closing the app: the export and the model download are told to stop FIRST, then `inner` runs (the recorder's
    /// shutdown, which can take a while and must not hold up their clean-up), then they are waited for, at most
    /// `CLOSE_WAIT`.
    pub fn shutdown_around(&mut self, inner: impl FnOnce(&mut Self)) {
        let mut jobs = self.editor_jobs();
        jobs.extend(self.downloads.job());
        let closing = export::begin_close(jobs);
        inner(self);
        closing.wait(CLOSE_WAIT, Duration::from_millis(50));
    }
}

/// Progress, result, Cancel and Export.
pub struct ExportBar {
    state: Entity<AppState>,
}

impl ExportBar {
    pub fn new(state: Entity<AppState>, _: &mut Window, _: &mut Context<Self>) -> ExportBar {
        ExportBar { state }
    }
}

impl Render for ExportBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme::current(cx);
        let s = self.state.read(cx);
        let view = s.ed.export.view.clone();
        let recording = s.recording;
        let open = s.ed.editor.session.is_some();

        let left = if view.exporting {
            div()
                .debug_selector(|| "export-progress".into())
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    div()
                        .truncate()
                        .text_size(px(13.))
                        .font_weight(FontWeight::MEDIUM)
                        .child(SharedString::from(view.stage.clone())),
                )
                .child(
                    div()
                        .debug_selector(|| "export-track".into())
                        .h(px(6.))
                        .rounded(px(3.))
                        .bg(t.surface_3)
                        .child(
                            div()
                                .debug_selector(|| "export-fill".into())
                                .h_full()
                                .w(relative(view.progress.clamp(0., 1.)))
                                .rounded(px(3.))
                                .bg(t.info),
                        ),
                )
                .into_any_element()
        } else {
            let full = if view.warning.is_empty() {
                view.result.clone()
            } else {
                format!("{}\n{}", view.result, view.warning)
            };
            div()
                .id("export-result")
                .debug_selector(|| "export-result".into())
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    div()
                        .truncate()
                        .text_size(px(13.))
                        .when(view.failed, |this| this.text_color(t.destructive_text))
                        .child(SharedString::from(view.result.clone())),
                )
                .when(!view.warning.is_empty(), |this| {
                    this.child(
                        // two lines at most; the tooltip has the rest
                        div()
                            .debug_selector(|| "export-warning".into())
                            .line_clamp(2)
                            .text_size(px(12.))
                            .line_height(px(14.))
                            .text_color(t.destructive_text)
                            .child(SharedString::from(view.warning.clone())),
                    )
                })
                .when(!full.is_empty(), |this| {
                    let full = SharedString::from(full);
                    this.tooltip(move |window, cx| Tooltip::new(full.clone()).build(window, cx))
                })
                .into_any_element()
        };

        let reveal = self.state.clone();
        let cancel = self.state.clone();
        let export = self.state.clone();
        let locked = recording && !view.exporting;
        div()
            .debug_selector(|| "export-bar".into())
            .flex()
            .items_center()
            .gap(px(8.))
            .h(px(if view.warning.is_empty() { 36. } else { 52. }))
            .child(div().flex_1().min_w_0().child(left))
            .when(view.can_reveal && !view.exporting, |this| {
                this.child(
                    div().debug_selector(|| "export-reveal".into()).child(
                        Button::new("export-reveal")
                            .ghost()
                            .small()
                            .label("Show in Videos")
                            .on_click(move |_, _, cx| reveal.update(cx, |s, cx| s.reveal_export(cx))),
                    ),
                )
            })
            .when(view.exporting, |this| {
                this.child(
                    div().debug_selector(|| "export-cancel".into()).child(
                        Button::new("export-cancel")
                            .outline()
                            .label("Cancel")
                            .disabled(view.cancelling)
                            .on_click(move |_, _, cx| cancel.update(cx, |s, cx| s.cancel_export(cx))),
                    ),
                )
            })
            .child(hinted(
                "export-start",
                locked.then(|| SharedString::from("Locked while recording")),
                Button::new("export-start")
                    .primary()
                    .icon(gpui_component::Icon::empty().path(Icon::Download.path()))
                    .label("Export")
                    .disabled(!open || view.exporting || recording || view.blocked)
                    .on_click(move |_, _, cx| export.update(cx, |s, cx| s.start_export(cx))),
            ))
    }
}

#[cfg(all(test, feature = "gpui-test", target_os = "linux"))]
mod tests {
    use std::{
        path::Path,
        sync::{
            atomic::{AtomicBool, Ordering},
            Arc, Mutex,
        },
    };

    use gpui::{AppContext as _, Entity, Modifiers, TestAppContext, VisualTestContext};
    use recorder::app::editor::Edit;
    use recorder::editor::{export::Exported, flow::Steps, probe::MediaInfo, project::EditProject};

    use crate::editor::tests::{at, editor, open};
    use crate::state::{AppState, Page};

    /// Exports at once; a set cancel flag makes it report the cancel.
    struct Fake;

    impl Steps for Fake {
        fn export(
            &self,
            _: &EditProject,
            _: Option<&Path>,
            progress: &mut dyn FnMut(f64),
            cancel: &AtomicBool,
        ) -> Result<Exported, String> {
            progress(0.4);
            if cancel.load(Ordering::SeqCst) {
                return Err("export cancelled".into());
            }
            Ok(Exported {
                path: "/v/a_edited.mp4".into(),
                leftover_part: None,
                note: Some("a note".into()),
            })
        }
        fn transcribe(&self, _: &Path, _: &Path, _: &str, _: bool, _: &Path, _: &AtomicBool) -> Result<(), String> {
            Ok(())
        }
        fn claim_srt(&self, video: &Path) -> Result<std::path::PathBuf, String> {
            Ok(video.with_extension("srt"))
        }
        fn probe(&self, _: &Path) -> Result<MediaInfo, String> {
            Err("not used".into())
        }
    }

    type Job = Box<dyn FnOnce() + Send>;
    /// The export worker a test has not run yet (the editor tests run one at a time).
    static JOB: Mutex<Option<Job>> = Mutex::new(None);

    fn run_job() {
        let job = JOB.lock().unwrap().take().expect("no export worker");
        job();
    }

    fn start(state: &Entity<AppState>, cx: &mut VisualTestContext) {
        state.update(cx, |s, _| {
            s.ed.deps.steps = |_| Arc::new(Fake);
            s.ed.deps.spawn = |job| {
                *JOB.lock().unwrap() = Some(job);
                Ok(())
            };
        });
        click(cx, "export-start");
    }

    fn click(cx: &mut VisualTestContext, selector: &'static str) {
        let middle = at(cx, selector).center();
        cx.simulate_click(middle, Modifiers::none());
        cx.run_until_parked();
    }

    /// The UI polls the worker's messages.
    fn deliver(cx: &mut VisualTestContext) {
        cx.executor().advance_clock(std::time::Duration::from_millis(200));
        cx.run_until_parked();
    }

    #[gpui::test]
    fn export_runs_and_show_in_videos_switches_page(cx: &mut TestAppContext) {
        let (state, cx, _lang) = editor(cx, "bar-run", 720., 520.);
        open(&state, cx, "/v/a.mp4");
        assert!(cx.debug_bounds("export-cancel").is_none() && cx.debug_bounds("export-reveal").is_none());
        start(&state, cx);
        at(cx, "export-progress");
        at(cx, "export-cancel");
        // a second press does not start another one
        click(cx, "export-start");
        state.update(cx, |s, cx| s.edit_session(Edit::Split, cx));
        run_job();
        deliver(cx);
        assert!(JOB.lock().unwrap().is_none());
        state.read_with(cx, |s, _| {
            assert!(!s.ed.export.view.exporting);
            assert_eq!(s.ed.export.view.result, "Saved /v/a_edited.mp4 (0.0 MB)");
            assert_eq!(s.ed.export.view.warning, "a note");
            assert_eq!(s.status, "Saved /v/a_edited.mp4 (0.0 MB)");
            assert_eq!(s.ed.editor.view().unwrap().segments.len(), 1, "cut while exporting");
        });
        at(cx, "export-warning");
        click(cx, "export-reveal");
        state.read_with(cx, |s, _| {
            assert_eq!((s.page, s.home_tab), (Page::Home, 1));
            assert_eq!(s.status, "Saved in /v, which is not the Videos folder");
        });
    }

    #[gpui::test]
    fn cancel_asks_the_worker_and_says_so(cx: &mut TestAppContext) {
        let (state, cx, _lang) = editor(cx, "bar-cancel", 720., 520.);
        open(&state, cx, "/v/a.mp4");
        start(&state, cx);
        click(cx, "export-cancel");
        state.read_with(cx, |s, _| {
            assert_eq!(s.ed.export.view.stage, "Cancelling\u{2026}");
            assert!(s.ed.export.view.cancelling);
        });
        run_job();
        deliver(cx);
        state.read_with(cx, |s, _| {
            assert_eq!(s.ed.export.view.result, "Export cancelled");
            assert!(!s.ed.export.view.exporting && !s.ed.export.view.can_reveal);
        });
    }

    #[gpui::test]
    fn export_is_locked_while_recording(cx: &mut TestAppContext) {
        let (state, cx, _lang) = editor(cx, "bar-recording", 720., 520.);
        open(&state, cx, "/v/a.mp4");
        state.update(cx, |s, cx| {
            s.recording = true;
            cx.notify();
        });
        cx.run_until_parked();
        start(&state, cx);
        assert!(JOB.lock().unwrap().is_none());
        state.read_with(cx, |s, _| assert!(!s.ed.export.view.exporting));
    }

    #[gpui::test]
    fn a_closed_window_keeps_the_export(cx: &mut TestAppContext) {
        let (state, cx, _lang) = editor(cx, "bar-closed", 720., 520.);
        open(&state, cx, "/v/a.mp4");
        start(&state, cx);
        cx.update(|window, _| window.remove_window());
        cx.run_until_parked();
        run_job();
        deliver(cx);
        let shown = state.clone();
        let (_, cx) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| crate::shell::Shell::new(shown, window, cx));
            gpui_component::Root::new(view, window, cx)
        });
        cx.run_until_parked();
        at(cx, "export-reveal");
        state.read_with(cx, |s, _| {
            assert_eq!(s.ed.export.view.result, "Saved /v/a_edited.mp4 (0.0 MB)")
        });
    }

    #[gpui::test]
    fn quit_cancels_the_jobs_before_the_recorder_and_waits_after(cx: &mut TestAppContext) {
        let (state, cx, _lang) = editor(cx, "bar-quit", 720., 520.);
        open(&state, cx, "/v/a.mp4");
        start(&state, cx);
        let jobs = state.read_with(cx, |s, _| s.editor_jobs());
        let [(cancel, working)] = &jobs[..] else {
            panic!("one job, not {}", jobs.len());
        };
        let worker = std::thread::spawn({
            let cancel = cancel.clone();
            move || {
                while !cancel.load(Ordering::SeqCst) {
                    std::thread::yield_now();
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
                run_job();
            }
        });
        state.update(cx, |s, _| {
            s.shutdown_around(|_| assert!(cancel.load(Ordering::SeqCst) && working.load(Ordering::SeqCst)));
        });
        assert!(!working.load(Ordering::SeqCst), "did not wait for the worker");
        worker.join().unwrap();
    }
}
