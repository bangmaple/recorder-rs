//! First-run setup: language, microphone, then the output folder and the record shortcut. Nothing is saved
//! until it is finished or skipped, so quitting in the middle shows it again.

use gpui::{
    div, px, AnyElement, App, AppContext, Context, Entity, FocusHandle, InteractiveElement, IntoElement, ParentElement,
    Render, SharedString, Styled, Subscription, Window,
};
use gpui_component::{scroll::ScrollableElement, searchable_list::SearchableVec, select::SelectEvent, FocusTrapElement as _};
use recorder::i18n::tr;

use crate::{
    mic::MicPicker,
    modal::{act, button, Look},
    pages::general::{hotkey_rows, language_labels},
    state::AppState,
    theme::{self, Tokens},
    widgets::{hinted, page_title, Choice, Opt},
};

struct Setup {
    state: Entity<AppState>,
    language: Choice,
    mic: Entity<MicPicker>,
    dialog: FocusHandle,
    next: FocusHandle,
    /// The step last drawn.
    step: Option<u8>,
    _subscriptions: Vec<Subscription>,
}

impl Setup {
    fn new(state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Setup {
        let s = state.read(cx);
        let (index, deps, step) = (s.controls.language_index, s.mic_deps, s.setup);
        let language = Choice::new(language_labels(), index, window, cx);
        let mic = cx.new(|cx| MicPicker::new(state.clone(), deps, window, cx));
        let subscriptions = vec![
            cx.observe_in(&state, window, |this, state, window, cx| {
                this.listen(cx);
                // a new step: the control that had the focus may be gone. Not on every change: an opening
                // dropdown is not in the drawn tree yet, and taking the focus then would close it.
                let step = state.read(cx).setup;
                if step != this.step {
                    this.step = step;
                    window.focus(&this.next, cx);
                }
                cx.notify();
            }),
            cx.subscribe_in(&language.state, window, |this, _, event, _, cx| {
                if let SelectEvent::<SearchableVec<Opt>>::Confirm(Some(index)) = event {
                    let index = *index as i32;
                    this.state.update(cx, |s, cx| s.set_language(index, cx));
                }
            }),
        ];
        let next = cx.focus_handle();
        window.focus(&next, cx);
        let mut setup = Setup {
            state,
            step,
            language,
            mic,
            dialog: cx.focus_handle(),
            next,
            _subscriptions: subscriptions,
        };
        setup.listen(cx);
        setup
    }

    /// The microphone is captured only on its own step, while it can be seen and nothing records.
    fn listen(&mut self, cx: &mut Context<Self>) {
        let s = self.state.read(cx);
        let live = s.setup == Some(1) && !s.window_hidden && !s.locked();
        self.mic.update(cx, |m, cx| m.set_live(live, cx));
    }

    fn folder(&self, t: &Tokens, cx: &App) -> AnyElement {
        let s = self.state.read(cx);
        let path: SharedString = if s.controls.out_dir.trim().is_empty() {
            recorder::platform::paths::video_dir().display().to_string().into()
        } else {
            s.controls.out_dir.clone().into()
        };
        let shortcuts = s.shortcuts_text.clone();
        let state = self.state.clone();
        let browse = act(move |window, cx| state.update(cx, |s, cx| s.browse(Some(window), s.opener, s.spawner, cx)));
        div()
            .flex()
            .flex_col()
            .items_start()
            .gap(px(12.))
            .child(
                hinted("setup-dir", Some(path.clone()), div().w_full().min_w_0().text_ellipsis_middle().child(path))
                    .w_full(),
            )
            .child(button("setup-browse", tr("Browse").into_owned(), Look::Outline, !s.locked(), None, t, browse))
            .children((!shortcuts.is_empty()).then(|| div().text_size(px(13.)).child(shortcuts.clone())))
            // no hotkey backend on macOS: promise no key there
            .children((shortcuts.is_empty() && !cfg!(target_os = "macos")).then(|| hotkey_rows(t)).into_iter().flatten().map(|row| row.w_full()))
            .into_any_element()
    }
}

impl Render for Setup {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme::current(cx);
        let s = self.state.read(cx);
        let (step, language) = (s.setup.unwrap_or(0), s.controls.language_index);
        self.language.sync(language_labels(), language, window, cx);
        let (title, content) = match step {
            0 => (tr("Language"), hinted("setup-language", None, self.language.render(false)).into_any_element()),
            1 => (tr("Microphone"), self.mic.clone().into_any_element()),
            _ => (tr("Output folder"), self.folder(&t, cx)),
        };
        let go = |to: u8| {
            let state = self.state.clone();
            act(move |_, cx| {
                state.update(cx, |s, cx| {
                    s.setup = Some(to);
                    cx.notify();
                })
            })
        };
        let finish = || {
            let state = self.state.clone();
            act(move |_, cx| state.update(cx, |s, cx| s.finish_setup(cx)))
        };
        let last = step == 2;
        let (label, forward) = if last { (tr("Finish"), finish()) } else { (tr("Next"), go(step + 1)) };
        let buttons = div()
            .flex()
            .flex_none()
            .flex_wrap()
            .gap(px(8.))
            .child(button("setup-skip", tr("Skip").into_owned(), Look::Outline, true, None, &t, finish()))
            .child(div().flex_1())
            .children((step > 0).then(|| {
                button("setup-back", tr("Back").into_owned(), Look::Outline, true, None, &t, go(step.saturating_sub(1)))
            }))
            .child(button("setup-next", label.into_owned(), Look::Primary, true, Some(&self.next), &t, forward));
        div()
            .id("setup")
            .debug_selector(|| "setup".into())
            // under the title bar, which still moves and closes the window
            .absolute()
            .top(px(40.))
            .bottom_0()
            .left_0()
            .right_0()
            .occlude()
            .flex()
            .flex_col()
            .gap(px(12.))
            .p(px(16.))
            .bg(t.background)
            .child(
                div().flex_1().min_h_0().child(
                    div()
                        .size_full()
                        .overflow_y_scrollbar()
                        .id("setup-step")
                        .child(div().flex().flex_col().gap(px(16.)).child(page_title(title.into_owned())).child(content)),
                ),
            )
            .child(buttons)
            .focus_trap("setup-trap", &self.dialog)
    }
}

pub fn view(state: &Entity<AppState>, window: &mut Window, cx: &mut App, _t: &Tokens) -> Option<AnyElement> {
    state.read(cx).setup?;
    let state = state.clone();
    // kept only while it is drawn: finishing drops it, and the microphone capture with it
    let setup = window.use_keyed_state("setup-view", cx, |window, cx| Setup::new(state, window, cx));
    Some(setup.into_any_element())
}
