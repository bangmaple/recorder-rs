//! The About page's card for other ffmpeg builds (`platform::ffmpeg_builds`). Only a click here downloads anything.

use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc,
};
use std::time::Duration;

use gpui::{div, px, Context, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement, Styled};
use recorder::platform::ffmpeg_builds::{self, Build, Store};
use recorder::i18n::{tr, trf};
use recorder::update::Downloader;

use crate::{
    modal::{act, button, Look},
    state::AppState,
    theme::Tokens,
};

pub struct FfmpegUi {
    /// `None`: no per-user folder, so no card.
    pub store: Option<Store>,
    /// Tests put a fake here.
    pub fetch: Arc<dyn Downloader>,
    /// The running download: build id, bytes so far, cancel flag.
    job: Option<(&'static str, u64, Arc<AtomicBool>)>,
    /// What the last click did.
    pub note: Option<String>,
}

impl Default for FfmpegUi {
    fn default() -> Self {
        FfmpegUi { store: Store::host(), fetch: Arc::new(ffmpeg_builds::downloader()), job: None, note: None }
    }
}

enum Report {
    Progress(u64),
    Done(Result<(), String>),
}

fn megabytes(bytes: u64) -> u64 {
    bytes.div_ceil(1_000_000)
}

impl AppState {
    fn ffmpeg_locked(&self) -> bool {
        self.locked() || self.ed.export.view.exporting || self.ffmpeg.job.is_some()
    }

    pub fn download_ffmpeg(&mut self, build: &'static Build, cx: &mut Context<Self>) {
        let Some(store) = self.ffmpeg.store.clone() else { return };
        if self.ffmpeg_locked() {
            return;
        }
        let (send, reports) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let (fetch, stop) = (self.ffmpeg.fetch.clone(), cancel.clone());
        let started = (self.spawner)(Box::new(move || {
            let progress = send.clone();
            let done = store.install(build, &*fetch, &stop, &move |n| {
                let _ = progress.send(Report::Progress(n));
            });
            let _ = send.send(Report::Done(done));
        }));
        if let Err(e) = started {
            self.ffmpeg.note = Some(trf("Could not start the download: {0}", &[&e]));
            cx.notify();
            return;
        }
        (self.ffmpeg.job, self.ffmpeg.note) = (Some((build.id, 0, cancel)), None);
        cx.notify();
        cx.spawn(async move |this, cx| loop {
            let report = match reports.try_recv() {
                Ok(report) => report,
                Err(mpsc::TryRecvError::Empty) => {
                    cx.background_executor().timer(Duration::from_millis(100)).await;
                    continue;
                }
                Err(mpsc::TryRecvError::Disconnected) => break,
            };
            let updated = this.update(cx, |this, cx| {
                match report {
                    Report::Progress(n) => {
                        if let Some(job) = &mut this.ffmpeg.job {
                            job.1 = n;
                        }
                    }
                    Report::Done(done) => {
                        this.ffmpeg.job = None;
                        this.ffmpeg.note = Some(match done {
                            Ok(()) => tr("Installed. Restart recorder-rs to use it.").into_owned(),
                            Err(e) => trf("Not installed, ffmpeg is unchanged: {0}", &[&e]),
                        });
                    }
                }
                cx.notify();
            });
            if updated.is_err() {
                break;
            }
        })
        .detach();
    }

    pub fn remove_ffmpeg(&mut self, cx: &mut Context<Self>) {
        let Some(store) = self.ffmpeg.store.as_ref() else { return };
        if self.ffmpeg_locked() {
            return;
        }
        ffmpeg_builds::release();
        self.ffmpeg.note = Some(match store.remove() {
            Ok(()) => tr("Removed. Restart recorder-rs to finish switching back.").into_owned(),
            Err(e) => trf("No longer selected, but: {0}", &[&e]),
        });
        cx.notify();
    }
}

pub fn ffmpeg_card(state: &Entity<AppState>, s: &AppState, t: &Tokens) -> Option<impl IntoElement> {
    let store = s.ffmpeg.store.as_ref().filter(|store| !store.builds.is_empty())?;
    let installed = store.installed().map(|b| b.id);
    let locked = s.ffmpeg_locked();
    let small = |text: String| div().text_size(px(13.)).text_color(t.muted_foreground).child(text);
    let rows = store.builds.iter().map(|build| {
        let running = s.ffmpeg.job.as_ref().filter(|(id, ..)| *id == build.id);
        let state = state.clone();
        let action = if let Some((_, _, cancel)) = running {
            let cancel = cancel.clone();
            button("ffmpeg-cancel", tr("Cancel").into_owned(), Look::Outline, true, None, t, act(move |_, _| cancel.store(true, Ordering::SeqCst)))
        } else if installed == Some(build.id) {
            let click = act(move |_, cx| state.update(cx, |s, cx| s.remove_ffmpeg(cx)));
            button("ffmpeg-remove", tr("Remove").into_owned(), Look::Outline, !locked, None, t, click)
        } else {
            let click = act(move |_, cx| state.update(cx, |s, cx| s.download_ffmpeg(build, cx)));
            button(build.id, tr("Download").into_owned(), Look::Outline, !locked, None, t, click)
        };
        let facts = trf("from {0} · {1} MB · {2}", &[&build.host(), &megabytes(build.download_size()), &build.licence]);
        let mut text = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .child(div().text_size(px(14.)).child(build.name))
            .child(div().debug_selector(|| format!("{}-facts-{facts}", build.id)).child(small(facts.clone())))
            .child(small(tr(build.contents).into_owned().into()));
        if let Some((_, done, _)) = running {
            text = text.child(small(trf("Downloading… {0} of {1} MB", &[&megabytes(*done), &megabytes(build.download_size())])));
        }
        div().flex().items_center().gap(px(8.)).child(text).child(action)
    });
    let problem = ffmpeg_builds::problem().map(|e| trf("The downloaded build is not used: {0}", &[&e]));
    Some(
        div()
            .debug_selector(|| "ffmpeg-card".into())
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(div().text_size(px(14.)).font_weight(FontWeight::MEDIUM).child(tr("Other ffmpeg builds").into_owned()))
            .child(small(tr("Optional. recorder-rs keeps its own or the system ffmpeg unless you download one of these.").into_owned()))
            .children(rows)
            .children(s.ffmpeg.note.clone().map(|n| div().debug_selector(|| "ffmpeg-note".into()).child(small(n))))
            .children(problem.map(small)),
    )
}
