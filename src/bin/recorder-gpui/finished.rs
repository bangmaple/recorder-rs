//! The finished card: what was just saved and what to do with it next.

use recorder::i18n::{trf};
use std::path::{Path, PathBuf};

use gpui::{
    div, prelude::FluentBuilder as _, px, ClipboardItem, Context, Entity, FontWeight, InteractiveElement,
    IntoElement, ParentElement, SharedString, Styled,
};
use recorder::app::{
    record::{file_name_of, FinishedRec},
    settings::{index_of, AFTER_RECORDS},
};
use recorder::editor::probe::probe_lenient;
use recorder::i18n::tr;
use recorder::settings::AfterRecord;

use crate::{
    modal::{act, button, Look},
    state::AppState,
    theme::Tokens,
};

pub struct Card {
    pub rec: FinishedRec,
    pub duration_s: Option<f64>,
    pub size_bytes: u64,
    /// The duration is not asked for yet: that needs the context (`with_host`).
    probe_due: bool,
}

impl AppState {
    /// Shows the card for `rec`, replacing the last one, and tells the desktop.
    pub fn show_finished(&mut self, rec: FinishedRec) {
        (self.sys.notify)(&tr("Recording saved"), &file_name_of(&rec.path));
        let size_bytes = std::fs::metadata(&rec.path).map_or(0, |m| m.len());
        self.finished = Some(Card { rec, duration_s: None, size_bytes, probe_due: true });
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
            move |play| play(&path).map_err(|code| trf("cannot open {0} (ShellExecute code {1})", &[&path.display(), &code])),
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

    fn dismiss_finished(&mut self, cx: &mut Context<Self>) {
        self.finished = None;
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

/// Under the page; hidden while the next recording runs.
pub fn card(state: &Entity<AppState>, s: &AppState, t: &Tokens) -> Option<impl IntoElement> {
    let card = s.finished.as_ref().filter(|_| !s.recording && !s.busy)?;
    let path = card.rec.path.clone();
    let video = !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("m4a"));
    let offer = s.store.stash.guide_undo_offer && s.settings().after_record == AfterRecord::Guide;
    type Run = fn(&mut AppState, &Path, &mut Context<AppState>);
    let action = |id: &'static str, label: SharedString, enabled: bool, run: Run| {
        let (state, path) = (state.clone(), path.clone());
        button(id, label, Look::Outline, enabled, None, t, act(move |_, cx| state.update(cx, |s, cx| run(s, &path, cx))))
    };
    let label = |msg: &'static str| SharedString::from(tr(msg));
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
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(8.))
                    .child(action("finished-play", label("Play"), true, |s, p, cx| s.play_path(p.into(), cx))) // tr
                    .child(action("finished-folder", label("Open folder"), true, |s, p, cx| { // tr
                        if let Some(dir) = p.parent() {
                            s.play_path(dir.into(), cx);
                        }
                    }))
                    .when(video, |d| {
                        d.child(action("finished-edit", label("Edit"), true, |s, p, cx| s.open_editor(vec![p.into()], cx))) // tr
                            // Task 12 turns it on
                            .child(action("finished-shrink", label("Shrink to size"), false, |_, _, _| {})) // tr
                    })
                    .child(action("finished-copy-file", label("Copy file"), true, |s, p, cx| match (s.sys.copy_file)(p) { // tr
                        Ok(()) => s.set_status(tr("File copied").into_owned(), cx),
                        Err(e) => s.set_status(e, cx),
                    }))
                    .child(action("finished-copy-path", label("Copy path"), true, |s, p, cx| { // tr
                        cx.write_to_clipboard(ClipboardItem::new_string(p.display().to_string()));
                        s.set_status(tr("Path copied").into_owned(), cx);
                    }))
                    .child(action("finished-transcript", label("Transcript"), s.no_whisper.is_empty(), |s, p, cx| { // tr
                        s.transcript(p.into(), cx)
                    }))
                    // Task 13 turns it on
                    .child(action("finished-workflow", label("Set up a workflow"), false, |_, _, _| {})) // tr
                    .child(action("finished-dismiss", label("Dismiss"), true, |s, _, cx| s.dismiss_finished(cx))), // tr
            )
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
