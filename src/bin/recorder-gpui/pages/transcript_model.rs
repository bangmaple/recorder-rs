//! The transcript model and language of the General page (`ui/components/transcript-model-section.slint`).

use std::borrow::Cow;

use gpui::{
    div, px, svg, Context, Entity, InteractiveElement, IntoElement, ParentElement, Render, SharedString, Styled,
    Subscription, Window,
};
use gpui_component::{button::Button, searchable_list::SearchableVec, select::SelectEvent, Disableable};
use recorder::app::models::model_items;
use recorder::i18n::tr;

use crate::{
    assets::Icon,
    state::AppState,
    theme::{self, Tokens},
    widgets::{hinted, Choice, Opt},
};

pub struct TranscriptModel {
    state: Entity<AppState>,
    model: Choice,
    language: Choice,
    _subscriptions: Vec<Subscription>,
}

fn model_labels() -> Vec<SharedString> {
    model_items().into_iter().map(|(_, label)| label.into()).collect()
}

fn language_labels() -> Vec<SharedString> {
    let auto: SharedString = tr("Auto-detect").into_owned().into();
    // native names are not translated
    std::iter::once(auto)
        .chain(
            [
                "English",
                "Tiếng Việt",
                "日本語",
                "한국어",
                "中文",
                "Español",
                "Français",
                "Deutsch",
            ]
            .map(SharedString::from),
        )
        .collect()
}

impl TranscriptModel {
    pub fn new(state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> TranscriptModel {
        let c = &state.read(cx).controls;
        let (model_index, language_index) = (c.transcript_model_index, c.transcript_language_index);
        let model = Choice::new(model_labels(), model_index, window, cx);
        let language = Choice::new(language_labels(), language_index, window, cx);
        let subscriptions = vec![
            cx.observe(&state, |_, _, cx| cx.notify()),
            cx.subscribe_in(&model.state, window, |this, _, event, _, cx| {
                if let SelectEvent::<SearchableVec<Opt>>::Confirm(Some(index)) = event {
                    let index = *index as i32;
                    this.state.update(cx, |s, cx| {
                        if !s.locked() {
                            s.edit(cx, |c| c.transcript_model_index = index);
                        }
                    });
                }
            }),
            cx.subscribe_in(&language.state, window, |this, _, event, _, cx| {
                if let SelectEvent::<SearchableVec<Opt>>::Confirm(Some(index)) = event {
                    let index = *index as i32;
                    this.state.update(cx, |s, cx| {
                        if !s.locked() {
                            s.edit(cx, |c| c.transcript_language_index = index);
                        }
                    });
                }
            }),
        ];
        TranscriptModel {
            state,
            model,
            language,
            _subscriptions: subscriptions,
        }
    }
}

fn label(text: Cow<'static, str>, t: &Tokens) -> impl IntoElement {
    div()
        .text_size(px(12.))
        .text_color(t.muted_foreground)
        .child(SharedString::from(text.into_owned()))
}

fn button(id: &'static str, text: Cow<'static, str>, icon: Option<Icon>, enabled: bool, t: &Tokens) -> Button {
    let color = t.foreground;
    let button = Button::new(id).outline().h(px(32.)).disabled(!enabled);
    match icon {
        Some(icon) => button.child(svg().path(icon.path()).size(px(16.)).text_color(color)),
        None => button,
    }
    .child(SharedString::from(text.into_owned()))
}

impl Render for TranscriptModel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme::current(cx);
        let s = self.state.read(cx);
        let (model_index, language_index) = (s.controls.transcript_model_index, s.controls.transcript_language_index);
        let view = s.downloads.view(s.model(), s.no_whisper);
        let locked = s.locked();
        let lock: Option<SharedString> = s.lock_hint().map(SharedString::from);
        self.model.sync(model_labels(), model_index, window, cx);
        self.language.sync(language_labels(), language_index, window, cx);

        let usable = !locked && view.model_lock.is_empty();
        let downloading = view.state == 1;
        let status = if view.model_lock.is_empty() {
            view.status.clone()
        } else {
            view.model_lock.clone()
        };
        let color = if view.state == 3 {
            t.destructive_text
        } else {
            t.muted_foreground
        };
        let (icon, text) = if downloading {
            (Icon::X, tr("Cancel"))
        } else {
            (Icon::Download, tr("Download"))
        };
        let state = self.state.clone();
        let download =
            button("model-download", text, Some(icon), usable && view.state != 2, &t).on_click(move |_, _, cx| {
                state.update(cx, |s, cx| {
                    if downloading {
                        s.cancel_download(cx)
                    } else {
                        s.download(s.downloader, cx)
                    }
                })
            });
        let state = self.state.clone();
        let delete = button("model-delete", tr("Delete"), None, !locked && view.state == 2, &t)
            .on_click(move |_, _, cx| state.update(cx, |s, cx| s.delete_model(cx)));

        div()
            .debug_selector(|| "model-section".into())
            .flex()
            .flex_col()
            .items_start()
            .gap(px(6.))
            .child(label(tr("Transcript model"), &t))
            .child(hinted("model", lock.clone(), self.model.render(!usable || downloading)))
            .child(
                div()
                    .debug_selector(|| "model-status".into())
                    .text_size(px(13.))
                    .text_color(color)
                    .child(SharedString::from(status)),
            )
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(hinted("download", None, download))
                    .child(hinted("delete", None, delete)),
            )
            .child(label(tr("Transcript language"), &t))
            .child(hinted(
                "model-language",
                lock,
                self.language.render(!usable || !view.language_lock.is_empty()),
            ))
            .children((!view.language_lock.is_empty()).then(|| {
                div()
                    .debug_selector(|| "language-lock".into())
                    .text_size(px(13.))
                    .text_color(t.muted_foreground)
                    .child(SharedString::from(view.language_lock.clone()))
            }))
    }
}
