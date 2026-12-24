//! The General page (`ui/pages/general.slint`); its Updates row is `update_card`.

use std::borrow::Cow;

use gpui::Rgba;
use gpui::{
    canvas, div, prelude::FluentBuilder as _, px, svg, AppContext, Context, Entity, FocusHandle, Focusable, FontWeight,
    InteractiveElement, IntoElement, ParentElement, Pixels, Render, SharedString, StatefulInteractiveElement, Styled,
    Subscription, TextRun, Window,
};
use gpui_component::{
    button::Button,
    input::{Input, InputEvent, InputState},
    searchable_list::SearchableVec,
    select::SelectEvent,
    tooltip::Tooltip,
    ActiveTheme, Disableable,
};
use recorder::i18n::tr;
use recorder::platform::caps::Capability;

use crate::{
    assets::Icon,
    modal::{act, button, Look},
    pages::transcript_model::TranscriptModel,
    state::{AppState, Page},
    theme::{self, Tokens},
    widgets::{hinted, page_title, setting_row, toggle, Choice, Opt},
};

/// The padding of the folder field's text, the width its elided copy has less than the field.
const PAD: f32 = 12.;

/// The fill of the folder field's elided copy, which has to hide the field's own text under it.
fn cover(t: &Tokens) -> Rgba {
    // `surface_1` is a 4 percent wash: on its own the field's text shows through
    t.background.blend(t.surface_1)
}

pub struct GeneralPage {
    state: Entity<AppState>,
    /// Takes the focus when the settings lock, which closes an open dropdown.
    focus: FocusHandle,
    language: Choice,
    after: Choice,
    model: Entity<TranscriptModel>,
    dir: Entity<InputState>,
    dir_width: Pixels,
    was_locked: bool,
    /// The language the placeholder was set in.
    shown_lang: recorder::i18n::Lang,
    _subscriptions: Vec<Subscription>,
}

impl GeneralPage {
    pub fn new(state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> GeneralPage {
        let s = state.read(cx);
        let (language_index, after_index, out_dir) = (
            s.controls.language_index,
            s.controls.after_record_index,
            s.controls.out_dir.clone(),
        );
        let was_locked = s.locked();
        let language = Choice::new(language_labels(), language_index, window, cx);
        let after = Choice::new(after_labels(), after_index, window, cx);
        let model = cx.new(|cx| TranscriptModel::new(state.clone(), window, cx));
        let dir = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder(tr("Default recordings folder").into_owned());
            input.set_value(out_dir, window, cx);
            input
        });
        let subscriptions = vec![
            cx.observe_in(&state, window, Self::follow),
            cx.subscribe_in(&language.state, window, |this, _, event, _, cx| {
                if let SelectEvent::<SearchableVec<Opt>>::Confirm(Some(index)) = event {
                    let index = *index as i32;
                    this.state.update(cx, |s, cx| s.set_language(index, cx));
                }
            }),
            cx.subscribe_in(&after.state, window, |this, _, event, _, cx| {
                if let SelectEvent::<SearchableVec<Opt>>::Confirm(Some(index)) = event {
                    let index = *index as i32;
                    this.state.update(cx, |s, cx| {
                        if !s.locked() {
                            s.edit(cx, |c| c.after_record_index = index);
                        }
                    });
                }
            }),
            cx.subscribe_in(&dir, window, |this, dir, event, _, cx| match event {
                // live text feeds REC at once; settings.json is written on Enter or focus loss only
                InputEvent::Change => {
                    let value = dir.read(cx).value().to_string();
                    this.state.update(cx, |s, cx| {
                        s.controls.out_dir = value;
                        cx.notify();
                    });
                }
                InputEvent::PressEnter { .. } | InputEvent::Blur => {
                    this.state.update(cx, |s, cx| s.commit_dir(cx));
                    cx.notify();
                }
                InputEvent::Focus => cx.notify(),
            }),
        ];
        GeneralPage {
            state,
            focus: cx.focus_handle(),
            language,
            after,
            model,
            dir,
            dir_width: px(0.),
            shown_lang: recorder::i18n::lang(),
            was_locked,
            _subscriptions: subscriptions,
        }
    }

    /// The state changed: push an outside folder into the field, and handle the start and end of a lock.
    fn follow(&mut self, state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) {
        let s = state.read(cx);
        let (out_dir, locked, shown) = (s.controls.out_dir.clone(), s.locked(), s.showing(Page::General));
        let focused = self.dir.focus_handle(cx).is_focused(window);
        if self.dir.read(cx).value().as_ref() != out_dir {
            self.dir
                .update(cx, |input, cx| input.set_value(out_dir.clone(), window, cx));
            state.update(cx, |s, _| s.dir_commit.external(&out_dir, focused));
        }
        // Every page follows the state, only the shown one may move the focus. A field being edited keeps it: its text
        // is saved when the user leaves it.
        if shown && locked && !self.was_locked && !focused {
            window.focus(&self.focus, cx);
        }
        // typed while the lock began (F12 pressed, then the field was left): save it as soon as the lock ends
        if !locked && self.was_locked && !focused {
            state.update(cx, |s, cx| s.commit_dir(cx));
        }
        self.was_locked = locked;
        cx.notify();
    }

    fn folder_row(
        &self,
        path: SharedString,
        locked: bool,
        lock: Option<SharedString>,
        t: &Tokens,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let focused = self.dir.focus_handle(cx).is_focused(window);
        let elided = !path.is_empty() && {
            let run = TextRun {
                len: path.len(),
                font: gpui::font(cx.theme().font_family.clone()),
                color: Default::default(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let size = px(14.);
            let text = window.text_system().shape_line(path.clone(), size, &[run], None);
            text.width > self.dir_width - px(2. * PAD)
        };
        let hint = lock.clone().or_else(|| (elided && !focused).then(|| path.clone()));
        let page = cx.entity();
        let seen = self.dir_width;
        let measure = canvas(
            move |bounds, window, cx| {
                let width = bounds.size.width;
                if width != seen {
                    window.defer(cx, move |_, cx| {
                        page.update(cx, |page, cx| {
                            page.dir_width = width;
                            cx.notify();
                        })
                    });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full();
        let dir = self.dir.clone();
        let (surface, foreground) = (cover(t), t.foreground);
        let field = div()
            .id("dir")
            .relative()
            .flex_1()
            .min_w_0()
            .debug_selector(|| "dir".into())
            .child(measure)
            .child(Input::new(&self.dir).disabled(locked).h(px(36.)))
            .when(elided && !focused, |d| {
                d.child(
                    div()
                        .id("dir-elided")
                        .debug_selector(|| "dir-elided".into())
                        .absolute()
                        .top(px(1.))
                        .bottom(px(1.))
                        .left(px(1.))
                        .right(px(1.))
                        .flex()
                        .items_center()
                        .px(px(PAD - 1.))
                        .rounded(theme::RADIUS_MD)
                        .bg(surface)
                        .text_size(px(14.))
                        .text_color(foreground)
                        .when(locked, |d| d.opacity(0.5))
                        .child(div().w_full().text_ellipsis_middle().child(path.clone()))
                        .when(!locked, |d| {
                            d.cursor_text()
                                .on_click(move |_, window, cx| dir.update(cx, |input, cx| input.focus(window, cx)))
                        }),
                )
            })
            .when_some(hint, |d, hint| {
                d.tooltip(move |window, cx| {
                    let hint = hint.clone();
                    Tooltip::element(move |_, _| {
                        div()
                            .debug_selector(|| "hint".into())
                            .max_w(px(440.))
                            .child(hint.clone())
                    })
                    .build(window, cx)
                })
            });

        let state = self.state.clone();
        let browse = Button::new("browse")
            .outline()
            .h(px(36.))
            .disabled(locked)
            .child(svg().path(Icon::FolderOpen.path()).size(px(16.)).text_color(foreground))
            .child(tr("Browse").into_owned())
            .on_click(move |_, window, cx| state.update(cx, |s, cx| s.browse(Some(window), s.opener, s.spawner, cx)));
        setting_row(
            tr("Output folder").into_owned(),
            div()
                .flex()
                .w_full()
                .gap(px(8.))
                .child(field)
                .child(hinted("browse", lock, browse)),
        )
    }
}

pub(crate) fn language_labels() -> Vec<SharedString> {
    let system: SharedString = tr("Use system language").into_owned().into();
    // native names are not translated
    std::iter::once(system)
        .chain(["English", "Tiếng Việt", "Français", "简体中文", "日本語"].map(SharedString::from))
        .collect()
}

fn after_labels() -> Vec<SharedString> {
    let mut v: Vec<SharedString> = ["Open in editor", "Play in default player", "Do nothing"] // tr
        .map(|l| SharedString::from(tr(l).into_owned()))
        .to_vec();
    v.push(tr("Show what's next").into_owned().into());
    v
}

/// Secondary text under or beside a control.
fn note(text: impl Into<SharedString>, t: &Tokens) -> impl IntoElement {
    div()
        .text_size(px(13.))
        .text_color(t.muted_foreground)
        .child(text.into())
}

fn translated(text: Cow<'static, str>) -> SharedString {
    text.into_owned().into()
}

/// The keys as they are when the compositor does not own them.
pub(crate) fn hotkey_rows(t: &Tokens) -> [gpui::Div; 2] {
    let key = div()
        .flex()
        .flex_none()
        .items_center()
        .h(px(26.))
        .px(px(10.))
        .bg(t.surface_1)
        .border_1()
        .border_color(t.border_hairline_strong)
        .rounded(theme::RADIUS_SM)
        .text_size(px(13.))
        .font_weight(FontWeight::MEDIUM)
        .child("F12");
    [
        setting_row(
            tr("Hotkey").into_owned(),
            div()
                .flex()
                .min_w_0()
                .items_center()
                .gap(px(8.))
                .child(key)
                .child(div().min_w_0().debug_selector(|| "hotkey-starts".into()).child(note(tr("starts and stops recording").into_owned(), t))),
        ),
        setting_row("", div().min_w_0().debug_selector(|| "hotkey-pause".into()).child(note(translated(tr("Shift+F12 pauses and resumes")), t))),
    ]
}

/// The desktop's screen picker on a worker; the app stays busy until the user answers.
fn select_screen_clicked(state: &Entity<AppState>, cx: &mut gpui::App) {
    #[cfg(target_os = "linux")]
    crate::host::with_host(state, cx, |h, c| {
        let authorize = h.read(|s| s.sys.authorize);
        recorder::app::record::select_screen(h, c, authorize);
    });
    #[cfg(not(target_os = "linux"))]
    let _ = (state, cx);
}

impl Render for GeneralPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let language_now = recorder::i18n::lang();
        if language_now != self.shown_lang {
            self.shown_lang = language_now;
            let placeholder = tr("Default recordings folder").into_owned();
            self.dir.update(cx, |input, cx| input.set_placeholder(placeholder, window, cx));
        }
        let t = theme::current(cx);
        let s = self.state.read(cx);
        let (language, after) = (s.controls.language_index, s.controls.after_record_index);
        self.language.sync(language_labels(), language, window, cx);
        self.after.sync(after_labels(), after, window, cx);
        let s = self.state.read(cx);
        let locked = s.locked();
        let lock: Option<SharedString> = s.lock_hint().map(SharedString::from);
        let shortcuts = s.shortcuts_text.clone();
        let portal = s.portal_available;
        let auto_transcript = s.controls.auto_transcript;
        let screenshot_copy = s.controls.screenshot_copy;
        let region = s.reasons.get(Capability::RegionScreenshot).to_owned();
        let path: SharedString = s.controls.out_dir.clone().into();
        let folder_row = self.folder_row(path, locked, lock.clone(), &t, window, cx);

        let switch =
            |id: &'static str, on: bool, label: SharedString, set: fn(&mut AppState, bool, &mut Context<AppState>)| {
                let state = self.state.clone();
                let toggle = toggle(id, on, locked, move |on, _, cx| {
                    let on = *on;
                    state.update(cx, |s, cx| set(s, on, cx));
                })
                .label(label);
                hinted(id, lock.clone(), toggle)
            };

        div()
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .gap(px(16.))
            .pr(px(12.))
            .child(page_title(tr("General").into_owned()))
            // applies live and is not locked while recording
            .child(setting_row(
                translated(tr("Language")),
                hinted("language", None, self.language.render(false)),
            ))
            .child(folder_row)
            .child(setting_row(
                tr("After recording").into_owned(),
                hinted("after", lock.clone(), self.after.render(locked)),
            ))
            .child(note(translated(tr("Audio recordings open in your player")), &t))
            .child({
                let state = self.state.clone();
                let open = act(move |_, cx| state.update(cx, |s, cx| s.open_workflows(cx)));
                let set_up = button("general-workflows", tr("Set up").into_owned(), Look::Outline, true, None, &t, open);
                setting_row(translated(tr("Workflows")), div().flex().child(set_up))
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap(px(6.))
                    .child(switch(
                        "auto-transcript",
                        auto_transcript,
                        tr("Create a text transcript (.srt) after each recording").into_owned().into(),
                        |s, on, cx| s.edit(cx, |c| c.auto_transcript = on),
                    ))
                    .child(note(
                        tr("Uses the local whisper model; runs in the background at low priority. \
                         Download the model below if missing.").into_owned(),
                        &t,
                    ))
                    .child(self.model.clone()),
            )
            .children(
                (!shortcuts.is_empty()).then(|| {
                    let text = div().min_w_0().debug_selector(|| "shortcuts-text".into()).child(note(shortcuts.clone(), &t));
                    setting_row(translated(tr("Shortcuts")), text)
                }),
            )
            .children(portal.then(|| {
                let state = self.state.clone();
                let select = Button::new("select-screen")
                    .on_click(move |_, _, cx| select_screen_clicked(&state, cx))
                    .outline()
                    .h(px(36.))
                    .disabled(locked)
                    .child(svg().path(Icon::Monitor.path()).size(px(16.)).text_color(t.foreground))
                    .child(translated(tr("Select screen")));
                setting_row(
                    translated(tr("Screen sharing")),
                    div()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .items_start()
                        .gap(px(6.))
                        .child(hinted("select-screen", lock.clone(), select))
                        .child(div().w_full().debug_selector(|| "screen-sharing-note".into()).child(note(
                            translated(tr(
                                "Your desktop asks which screen to share. Choose it once here and recordings \
                                 reuse the choice.",
                            )),
                            &t,
                        ))),
                )
            }))
            // no hotkey backend on macOS: promise no key there
            .children((shortcuts.is_empty() && !cfg!(target_os = "macos")).then(|| hotkey_rows(&t)).into_iter().flatten())
            .child(crate::update_card::update_card(&self.state, self.state.read(cx), &t))
            .child(setting_row(
                translated(tr("Screenshots")),
                div()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap(px(6.))
                    .child(switch(
                        "screenshot-copy",
                        screenshot_copy,
                        translated(tr("Copy screenshots to the clipboard")),
                        |s, on, cx| s.edit(cx, |c| c.screenshot_copy = on),
                    ))
                    .children((!cfg!(target_os = "macos")).then(|| {
                        note(translated(tr("Ctrl+F12 takes a screenshot, Ctrl+Shift+F12 a region")), &t)
                    }))
                    .children(
                        (!region.is_empty())
                            .then(|| div().debug_selector(|| "region-reason".into()).child(note(region, &t))),
                    ),
            ))
            .child(div().debug_selector(|| "page-bottom".into()).h(px(1.)).flex_none())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_elided_folder_hides_the_text_under_it() {
        for dark in [false, true] {
            assert_eq!(super::cover(&crate::theme::tokens(dark)).a, 1., "dark={dark}");
        }
    }
}
