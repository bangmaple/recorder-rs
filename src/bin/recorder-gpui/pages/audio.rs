//! The Audio page (`ui/pages/audio.slint`).

use recorder::i18n::{tr};
use gpui::{
    div, px, AppContext, Context, Entity, FocusHandle, InteractiveElement, IntoElement, ParentElement, Render, SharedString,
    Styled, Subscription, Window,
};
use gpui_component::{searchable_list::SearchableVec, select::SelectEvent};

use crate::{
    mic::MicPicker,
    state::{AppState, Page},
    theme,
    widgets::{hinted, page_title, setting_row, Choice, Opt},
};

fn source_labels() -> Vec<SharedString> {
    ["None", "System sound", "Microphone", "Both"] // tr
        .map(|l| SharedString::from(tr(l).into_owned()))
        .to_vec()
}

pub struct AudioPage {
    state: Entity<AppState>,
    /// Takes the focus when the settings lock, which closes an open dropdown.
    focus: FocusHandle,
    source: Choice,
    was_locked: bool,
    mic: Entity<MicPicker>,
    _subscriptions: Vec<Subscription>,
}

impl AudioPage {
    pub fn new(state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> AudioPage {
        let s = state.read(cx);
        let (index, was_locked, deps) = (s.controls.audio_index, s.locked(), s.mic_deps);
        let source = Choice::new(source_labels(), index, window, cx);
        let mic = cx.new(|cx| MicPicker::new(state.clone(), deps, window, cx));
        let subscriptions = vec![
            cx.observe_in(&state, window, |this, state, window, cx| {
                Self::listen(&this.mic, &state, cx);
                let s = state.read(cx);
                let (locked, shown) = (s.locked(), s.showing(Page::Audio));
                // every page follows the state, only the shown one may move the focus
                if shown && locked && !this.was_locked {
                    window.focus(&this.focus, cx);
                }
                this.was_locked = locked;
                cx.notify();
            }),
            cx.subscribe_in(&source.state, window, |this, _, event, _, cx| {
                if let SelectEvent::<SearchableVec<Opt>>::Confirm(Some(index)) = event {
                    let index = *index as i32;
                    this.state.update(cx, |s, cx| {
                        if !s.locked() {
                            s.edit(cx, |c| c.audio_index = index);
                        }
                    });
                }
            }),
        ];
        Self::listen(&mic, &state, cx);
        AudioPage {
            mic,
            state,
            focus: cx.focus_handle(),
            source,
            was_locked,
            _subscriptions: subscriptions,
        }
    }

    /// The microphone is captured only while its level bar can be seen and nothing records.
    fn listen(mic: &Entity<MicPicker>, state: &Entity<AppState>, cx: &mut Context<Self>) {
        let s = state.read(cx);
        let live = s.showing(Page::Audio) && !s.window_hidden && !s.locked();
        mic.update(cx, |m, cx| m.set_live(live, cx));
    }
}

impl Render for AudioPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme::current(cx);
        let s = self.state.read(cx);
        let (index, locked) = (s.controls.audio_index, s.locked());
        let lock: Option<SharedString> = s.lock_hint().map(SharedString::from);
        self.source.sync(source_labels(), index, window, cx);
        div()
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .gap(px(16.))
            .pr(px(12.))
            .child(page_title(tr("Audio").into_owned()))
            .child(setting_row(
                tr("Source").into_owned(),
                hinted("source", lock, self.source.render(locked)),
            ))
            .child(setting_row(tr("Microphone").into_owned(), self.mic.clone()))
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(t.muted_foreground)
                    .child(tr("Also available as the speaker and microphone buttons in the toolbar.").into_owned()),
            )
            .child(div().debug_selector(|| "page-bottom".into()).h(px(1.)).flex_none())
    }
}
