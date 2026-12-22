//! The output and subtitle cards (`ui/pages/editor-output.slint`).

use recorder::i18n::{tr_known};
use std::borrow::Cow;

use gpui::{
    div, prelude::FluentBuilder as _, px, Context, Entity, Focusable as _, FontWeight, InteractiveElement, IntoElement,
    Keystroke, ParentElement, Render, SharedString, StatefulInteractiveElement as _, Styled, Subscription, Window,
};
use gpui_component::{
    button::Button, searchable_list::SearchableVec, select::Select, select::SelectEvent, Disableable, Sizable,
};
use recorder::settings::Codec;
use recorder::app::{editor::Edit, models::Downloader};
use recorder::editor::{
    output_ui::{self, OutputDraftView, OutputPage},
    subtitles::ModelChoice,
};
use recorder::i18n::tr;

use super::adjust::{card, section_header};
use crate::{
    assets::Icon,
    state::AppState,
    theme,
    widgets::{toggle, Choice, Opt},
};

impl AppState {
    /// A pick on one of the two cards. The model and language are the settings' values too: a changed one is written
    /// back, and the settings glue saves it.
    pub fn pick_output(&mut self, pick: impl FnOnce(&mut OutputDraftView), cx: &mut Context<Self>) {
        if self.ed.export.view.exporting {
            return;
        }
        let Some(before) = self.ed.editor.session.as_ref().map(output_ui::view_of) else {
            return;
        };
        let mut view = before;
        pick(&mut view);
        if view == before {
            return;
        }
        self.edit_session(Edit::Output(view), cx);
        self.downloads.recheck(&self.model_folder);
        let Some(after) = self.ed.editor.session.as_ref().map(output_ui::view_of) else {
            return;
        };
        if (after.sub_model_index, after.sub_lang_index) != (before.sub_model_index, before.sub_lang_index) {
            self.edit(cx, |c| {
                c.transcript_model_index = after.sub_model_index;
                c.transcript_language_index = after.sub_lang_index;
            });
        }
    }

    /// The open session follows the model and language picked in Settings (one source of truth).
    pub fn follow_transcript_settings(&mut self, cx: &mut Context<Self>) {
        let model = self.model();
        let language = output_ui::lang_from_index(self.controls.transcript_language_index);
        match self.ed.editor.session.as_mut() {
            Some(s) if (s.sub_model, s.sub_language.as_str()) != (model, language) => {
                (s.sub_model, s.sub_language) = (model, language.into());
            }
            _ => return,
        }
        self.editor_changed(false, cx);
    }

    /// The editor card's Download button: the session's model, also while recording; not while an export runs.
    pub fn download_session_model(&mut self, downloader: Downloader, cx: &mut Context<Self>) {
        let choice = self.ed.editor.session.as_ref().map(|s| s.sub_model);
        if let Some(choice) = choice {
            self.download_model(choice, downloader, cx);
        }
    }

    fn output_page(&self) -> Option<OutputPage> {
        self.ed.editor.session.as_ref().map(|s| self.downloads.page(s))
    }
}

/// A dropdown that stores its pick in one field of the drafts.
fn choice(
    state: &Entity<AppState>,
    labels: &[&str],
    field: fn(&mut OutputDraftView, i32),
    window: &mut Window,
    subscriptions: &mut Vec<Subscription>,
    cx: &mut gpui::App,
) -> Choice {
    let choice = Choice::new(owned(labels), -1, window, cx);
    let state = state.clone();
    subscriptions.push(window.subscribe(
        &choice.state,
        cx,
        move |_, event: &SelectEvent<SearchableVec<Opt>>, _, cx| {
            let SelectEvent::Confirm(Some(index)) = event else {
                return;
            };
            let index = *index as i32;
            state.update(cx, |s, cx| s.pick_output(|v| field(v, index), cx));
        },
    ));
    choice
}

fn owned(labels: &[&str]) -> Vec<SharedString> {
    labels.iter().map(|l| SharedString::from(tr_known(l).into_owned())).collect()
}

/// Shows `index` and closes a list left open when the controls lock.
fn sync(choice: &Choice, labels: &[&str], index: i32, locked: bool, window: &mut Window, cx: &mut gpui::App) {
    choice.sync(owned(labels), index, window, cx);
    if locked && choice.state.focus_handle(cx).is_focused(window) {
        // the list has the focus only while it is open: press Escape for the user
        window.defer(cx, |window, cx| {
            if let Ok(escape) = Keystroke::parse("escape") {
                window.dispatch_keystroke(escape, cx);
            }
        });
    }
}

fn select(choice: &Choice, id: &'static str, disabled: bool) -> impl IntoElement {
    let select: Select<SearchableVec<Opt>> = Select::new(&choice.state);
    div()
        .debug_selector(move || id.into())
        .w_full()
        .child(select.disabled(disabled).small().w_full().h(px(28.)))
}

fn muted(text: impl Into<SharedString>, cx: &gpui::App) -> gpui::Div {
    div()
        .text_size(px(12.))
        .text_color(theme::current(cx).muted_foreground)
        .child(text.into())
}

/// A caption over a control.
fn field(label: impl Into<SharedString>, control: impl IntoElement, cx: &gpui::App) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap(px(3.))
        .child(muted(label, cx).truncate())
        .child(control)
}

fn translated(text: Cow<'static, str>) -> SharedString {
    text.into_owned().into()
}

const FPS: [&str; 5] = ["Keep original", "24 fps", "30 fps", "60 fps", "120 fps"]; // tr
const RES: [&str; 6] = ["Keep original", "2160p (4K)", "1440p", "1080p", "720p", "480p"]; // tr
const CODEC: [&str; 3] = ["HEVC", "H.264", "AV1"];
const AUDIO: [&str; 2] = ["AAC", "Opus"];
const QUALITY: [&str; 3] = ["Small", "Balanced", "High"]; // tr
const MODE: [&str; 4] = ["Off", "Sidecar .srt", "Embed in video", "Burn in"]; // tr
const LANGUAGE: [&str; 9] = [
    "Auto-detect", // tr
    "English", // tr
    "Vietnamese", // tr
    "Japanese", // tr
    "Korean", // tr
    "Chinese", // tr
    "Spanish", // tr
    "French", // tr
    "German", // tr
];
const MODEL: [&str; 5] = ["tiny.en", "base.en", "base", "small", "large-v3-turbo-q5_0"];

/// Frame rate, size, codec and quality.
pub struct OutputPanel {
    state: Entity<AppState>,
    fps: Choice,
    res: Choice,
    codec: Choice,
    audio: Choice,
    quality: Choice,
    open: bool,
    _subscriptions: Vec<Subscription>,
}

impl OutputPanel {
    pub fn new(state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> OutputPanel {
        let mut subs = Vec::new();
        let fps = choice(&state, &FPS, |v, i| v.fps_index = i, window, &mut subs, cx);
        let res = choice(&state, &RES, |v, i| v.res_index = i, window, &mut subs, cx);
        let codec = choice(&state, &CODEC[..2], |v, i| v.codec_index = i, window, &mut subs, cx);
        let audio = choice(&state, &AUDIO, |v, i| v.opus_index = i, window, &mut subs, cx);
        let quality = choice(&state, &QUALITY, |v, i| v.quality_index = i, window, &mut subs, cx);
        OutputPanel {
            state,
            fps,
            res,
            codec,
            audio,
            quality,
            open: true,
            _subscriptions: subs,
        }
    }
}

impl Render for OutputPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let s = self.state.read(cx);
        let locked = s.ed.export.view.exporting;
        let Some(page) = s.output_page() else {
            return div();
        };
        let d = page.drafts;
        // AV1 only where libsvtav1 works; HEVC nobody chose is exported as H.264 without a GPU
        let caps = s.codec_caps;
        let mut codecs = CODEC[..if caps.av1_export || d.codec_index == 2 { 3 } else { 2 }].to_vec();
        if caps.software_only && s.ed.editor.session.as_ref().is_some_and(|e| e.codec_auto && e.codec == Codec::Hevc) {
            codecs[0] = "Auto (H.264)"; // tr
        }
        sync(&self.fps, &FPS, d.fps_index, locked, window, cx);
        sync(&self.res, &RES, d.res_index, locked, window, cx);
        sync(&self.codec, &codecs, d.codec_index, locked, window, cx);
        sync(&self.audio, &AUDIO, d.opus_index, locked, window, cx);
        sync(&self.quality, &QUALITY, d.quality_index, locked, window, cx);

        let panel = cx.entity();
        let header = section_header("output", "Output", self.open, None, move |_, cx| { // tr
            panel.update(cx, |this, cx| {
                this.open = !this.open;
                cx.notify();
            })
        });
        let card = card(cx).debug_selector(|| "output-card".into());
        if !self.open {
            return card.child(header);
        }

        // smooth interpolation needs a chosen frame rate
        let can_smooth = d.fps_index != 0 && !locked;
        let state = self.state.clone();
        let flip = move |on: bool, cx: &mut gpui::App| state.update(cx, |s, cx| s.pick_output(|v| v.smooth = on, cx));
        let flip_label = flip.clone();
        let t = theme::current(cx);
        let smooth = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(div().debug_selector(|| "out-smooth".into()).flex_none().child(toggle(
                "out-smooth",
                d.smooth,
                !can_smooth,
                move |on, _, cx| flip(*on, cx),
            )))
            .child(
                div()
                    .id("out-smooth-label")
                    .flex_1()
                    .min_w_0()
                    .text_size(px(13.))
                    .when(!can_smooth, |this| this.text_color(t.muted_foreground))
                    .when(can_smooth, |this| {
                        this.cursor_pointer()
                            .on_click(move |_, _, cx| flip_label(!d.smooth, cx))
                    })
                    .child(tr("Smooth (motion interpolation)").into_owned()),
            );

        let body = div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(field(tr("Frame rate").into_owned(), select(&self.fps, "out-fps", locked), cx))
            .child(smooth)
            .child(muted(tr("Slow, can smear fast motion").into_owned(), cx))
            .child(field(tr("Resolution").into_owned(), select(&self.res, "out-res", locked), cx))
            .when(page.upscale, |this| {
                this.child(
                    div()
                        .debug_selector(|| "out-upscaling".into())
                        .text_size(px(12.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(tr("Upscaling").into_owned()),
                )
            })
            // the reason for each choice is in the caption: the column is too narrow for it inside the Select
            .child(field(
                if d.codec_index == 0 {
                    "Codec (smaller files)" // tr
                } else {
                    "Codec (most compatible)" // tr
                },
                select(&self.codec, "out-codec", locked),
                cx,
            ))
            .when(d.codec_index == 2, |this| this.child(field(tr("Audio").into_owned(), select(&self.audio, "out-audio", locked), cx)))
            .child(field(tr("Quality").into_owned(), select(&self.quality, "out-quality", locked), cx))
            .child(muted(page.estimate, cx).debug_selector(|| "out-estimate".into()));
        card.child(div().flex().flex_col().child(header).child(body.pt(px(4.))))
    }
}

/// Subtitle mode, language and model.
pub struct SubtitlesPanel {
    state: Entity<AppState>,
    mode: Choice,
    language: Choice,
    model: Choice,
    open: bool,
    _subscriptions: Vec<Subscription>,
}

impl SubtitlesPanel {
    pub fn new(state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> SubtitlesPanel {
        let mut subs = Vec::new();
        let mode = choice(&state, &MODE, |v, i| v.sub_mode_index = i, window, &mut subs, cx);
        let language = choice(&state, &LANGUAGE, |v, i| v.sub_lang_index = i, window, &mut subs, cx);
        let model = choice(&state, &MODEL, |v, i| v.sub_model_index = i, window, &mut subs, cx);
        SubtitlesPanel {
            state,
            mode,
            language,
            model,
            open: true,
            _subscriptions: subs,
        }
    }
}

/// Size and character of the model in the caption: the column is too narrow for them inside the Select.
fn model_caption(model: ModelChoice) -> SharedString {
    translated(match output_ui::model_to_index(model) {
        0 => tr("Model (74 MiB, fast)"),
        1 => tr("Model (141 MiB, better)"),
        2 => tr("Model (141 MiB, multilingual)"),
        3 => tr("Model (465 MiB, multilingual)"),
        _ => tr("Model (547 MiB, best)"),
    })
}

impl Render for SubtitlesPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let s = self.state.read(cx);
        let locked = s.ed.export.view.exporting;
        let downloading = s.downloads.job().is_some();
        let Some(page) = s.output_page() else {
            return div();
        };
        let d = page.drafts;
        let lang_locked = locked || !page.language_lock.is_empty();
        sync(&self.mode, &MODE, d.sub_mode_index, locked, window, cx);
        sync(&self.language, &LANGUAGE, d.sub_lang_index, lang_locked, window, cx);
        sync(&self.model, &MODEL, d.sub_model_index, locked, window, cx);

        let panel = cx.entity();
        let header = section_header("subtitles", "Subtitles", self.open, None, move |_, cx| { // tr
            panel.update(cx, |this, cx| {
                this.open = !this.open;
                cx.notify();
            })
        });
        let card = card(cx).debug_selector(|| "subtitles-card".into());
        if !self.open {
            return card.child(header);
        }

        let t = theme::current(cx);
        let button = |id: &'static str, label: SharedString, icon: Icon, enabled: bool| {
            Button::new(id)
                .outline()
                .small()
                .h(px(28.))
                .icon(gpui_component::Icon::empty().path(icon.path()))
                .label(label)
                .disabled(!enabled)
        };
        let state = self.state.clone();
        let download = button(
            "sub-download",
            tr("Download").into_owned().into(),
            Icon::Download,
            !page.model_present && !downloading && !locked,
        )
        .on_click(move |_, _, cx| state.update(cx, |s, cx| s.download_session_model(s.downloader, cx)));
        let state = self.state.clone();
        let cancel = button("sub-cancel", tr("Cancel").into_owned().into(), Icon::X, !locked)
            .on_click(move |_, _, cx| state.update(cx, |s, cx| s.cancel_download(cx)));

        let body = div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(field(tr("Make subtitles").into_owned(), select(&self.mode, "sub-mode", locked), cx))
            .child(field(tr("Language").into_owned(), select(&self.language, "sub-lang", lang_locked), cx))
            .when(!page.language_lock.is_empty(), |this| {
                this.child(muted(page.language_lock.clone(), cx).debug_selector(|| "sub-lang-lock".into()))
            })
            .child(field(
                model_caption(output_ui::model_from_index(d.sub_model_index)),
                select(&self.model, "sub-model", locked),
                cx,
            ))
            .child(
                div()
                    .debug_selector(|| "sub-status".into())
                    .text_size(px(12.))
                    .text_color(if page.model_present {
                        t.foreground
                    } else {
                        t.muted_foreground
                    })
                    .child(page.model_status),
            )
            // one under the other: side by side they do not fit the narrowest column
            .child(
                div()
                    .flex()
                    .child(div().debug_selector(|| "sub-download".into()).child(download)),
            )
            // takes no room until a download runs
            .when(downloading, |this| {
                this.child(
                    div()
                        .flex()
                        .child(div().debug_selector(|| "sub-cancel".into()).child(cancel)),
                )
            })
            .when(!page.warning.is_empty(), |this| {
                this.child(
                    div()
                        .debug_selector(|| "sub-warning".into())
                        .text_size(px(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.destructive_text)
                        .child(page.warning),
                )
            })
            .child(muted(tr("Subtitles are made from the exported video.").into_owned(), cx));
        card.child(div().flex().flex_col().child(header).child(body.pt(px(4.))))
    }
}

#[cfg(all(test, feature = "gpui-test", target_os = "linux"))]
mod tests {
    use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext};
    use recorder::editor::{output_ui, session::SubtitleChoice, subtitles::ModelChoice};

    use crate::editor::tests::{at, editor, open};
    use crate::state::AppState;

    fn click(cx: &mut VisualTestContext, selector: &'static str) {
        let middle = at(cx, selector).center();
        cx.simulate_click(middle, Modifiers::none());
        cx.run_until_parked();
    }

    fn pick(cx: &mut VisualTestContext, select: &'static str, row: &'static str) {
        click(cx, select);
        click(cx, row);
    }

    fn drafts(state: &Entity<AppState>, cx: &mut VisualTestContext) -> output_ui::OutputDraftView {
        state.read_with(cx, |s, _| output_ui::view_of(s.ed.editor.session.as_ref().unwrap()))
    }

    #[gpui::test]
    fn picks_are_stored_in_the_session(cx: &mut TestAppContext) {
        let (state, cx, _lang) = editor(cx, "output-picks", 1100., 2400.);
        open(&state, cx, "/v/a.mp4");
        // smooth needs a frame rate
        click(cx, "out-smooth");
        assert!(!drafts(&state, cx).smooth);
        pick(cx, "out-fps", "row-2");
        click(cx, "out-smooth");
        assert_eq!((drafts(&state, cx).fps_index, drafts(&state, cx).smooth), (2, true));
        pick(cx, "out-fps", "row-0");
        assert!(!drafts(&state, cx).smooth);
        assert!(cx.debug_bounds("out-upscaling").is_none());
        pick(cx, "out-res", "row-1");
        at(cx, "out-upscaling");
        pick(cx, "out-codec", "row-1");
        pick(cx, "out-quality", "row-2");
        state.read_with(cx, |s, _| {
            let session = s.ed.editor.session.as_ref().unwrap();
            let d = output_ui::view_of(session);
            assert_eq!((d.res_index, d.codec_index, d.quality_index), (1, 1, 2));
            assert_eq!(s.downloads.page(session).estimate, output_ui::estimate_line(session));
        });
    }

    #[gpui::test]
    fn av1_export_offers_opus(cx: &mut TestAppContext) {
        let (state, cx, _lang) = editor(cx, "output-av1", 1100., 2400.);
        open(&state, cx, "/v/a.mp4");
        assert!(cx.debug_bounds("out-audio").is_none());
        state.update(cx, |s, cx| {
            s.codec_caps.av1_export = true;
            cx.notify();
        });
        pick(cx, "out-codec", "row-2");
        pick(cx, "out-audio", "row-1");
        assert_eq!((drafts(&state, cx).codec_index, drafts(&state, cx).opus_index), (2, 1));
    }

    #[gpui::test]
    fn model_and_language_are_the_settings_values(cx: &mut TestAppContext) {
        let (state, cx, _lang) = editor(cx, "output-model", 1100., 2400.);
        open(&state, cx, "/v/a.mp4");
        state.update(cx, |s, cx| s.edit(cx, |c| c.transcript_model_index = 0));
        cx.run_until_parked();
        at(cx, "sub-lang-lock");
        assert!(cx.debug_bounds("sub-warning").is_none());
        pick(cx, "sub-mode", "row-1");
        at(cx, "sub-warning");
        pick(cx, "sub-model", "row-2");
        assert!(cx.debug_bounds("sub-lang-lock").is_none());
        pick(cx, "sub-lang", "row-2");
        state.read_with(cx, |s, _| {
            assert_eq!(
                (s.controls.transcript_model_index, s.controls.transcript_language_index),
                (2, 2)
            );
            let session = s.ed.editor.session.as_ref().unwrap();
            assert_eq!(
                (session.sub_model, session.sub_language.as_str()),
                (ModelChoice::Base, "vi")
            );
            assert_eq!(session.subtitles_after_export, Some(SubtitleChoice::Sidecar));
        });
        // and the other way round
        state.update(cx, |s, cx| s.edit(cx, |c| c.transcript_model_index = 3));
        cx.run_until_parked();
        assert_eq!(drafts(&state, cx).sub_model_index, 3);
    }

    #[gpui::test]
    fn download_and_cancel_follow_the_model(cx: &mut TestAppContext) {
        let (state, cx, _lang) = editor(cx, "output-download", 1100., 2400.);
        open(&state, cx, "/v/a.mp4");
        // the worker never runs: the download stays "running"
        state.update(cx, |s, _| s.spawner = |_| Ok(()));
        assert!(cx.debug_bounds("sub-cancel").is_none());
        state.update(cx, |s, cx| {
            s.recording = true; // recording does not stop a download from the editor
            cx.notify();
        });
        click(cx, "sub-download");
        at(cx, "sub-cancel");
        let (cancel, _) = state.read_with(cx, |s, _| s.downloads.job()).expect("nothing started");
        click(cx, "sub-cancel");
        assert!(cancel.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[gpui::test]
    fn a_model_on_disk_disables_download(cx: &mut TestAppContext) {
        let (state, cx, _lang) = editor(cx, "output-present", 1100., 2400.);
        let folder = state.read_with(cx, |s, _| s.model_folder.clone());
        std::fs::create_dir_all(&folder).unwrap();
        for model in recorder::editor::subtitles::ALL {
            let file = std::fs::File::create(folder.join(model.file_name())).unwrap();
            file.set_len(model.bytes()).unwrap();
        }
        state.update(cx, |s, _| s.spawner = |_| Ok(()));
        open(&state, cx, "/v/a.mp4");
        click(cx, "sub-download");
        assert!(state.read_with(cx, |s, _| s.downloads.job().is_none()));
    }

    #[gpui::test]
    fn controls_are_locked_while_exporting(cx: &mut TestAppContext) {
        let (state, cx, _lang) = editor(cx, "output-locked", 1100., 2400.);
        open(&state, cx, "/v/a.mp4");
        state.update(cx, |s, _| s.spawner = |_| Ok(()));
        click(cx, "out-quality");
        at(cx, "row-2");
        state.update(cx, |s, cx| {
            s.ed.export.view.exporting = true;
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("row-2").is_none(), "the open list stayed");
        let before = drafts(&state, cx);
        click(cx, "out-fps");
        assert!(cx.debug_bounds("row-2").is_none(), "a locked list opened");
        click(cx, "sub-download");
        assert_eq!(drafts(&state, cx), before);
        state.read_with(cx, |s, _| assert!(s.downloads.job().is_none()));
    }

    #[gpui::test]
    fn cards_fold_and_fit_the_narrow_column(cx: &mut TestAppContext) {
        let (state, cx, _lang) = editor(cx, "output-narrow", 640., 2400.);
        open(&state, cx, "/v/a.mp4");
        for (card, inside) in [("output-card", "out-fps"), ("subtitles-card", "sub-model")] {
            let (card, inside) = (at(cx, card), at(cx, inside));
            assert!(
                inside.left() >= card.left() && inside.right() <= card.right(),
                "{inside:?} {card:?}"
            );
        }
        click(cx, "fold-output");
        assert!(cx.debug_bounds("out-fps").is_none());
        at(cx, "sub-model");
    }
}
