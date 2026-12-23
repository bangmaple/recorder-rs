//! The Video page (`ui/pages/video.slint` and its Mouse, Webcam and Text sections).

use std::borrow::Cow;

use gpui::{
    div, px, AppContext, Context, Div, Entity, FocusHandle, Focusable, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Render, SharedString, Styled, Subscription, Window,
};
use gpui_component::{
    button::Button,
    input::{Input, InputEvent, InputState},
    searchable_list::SearchableVec,
    select::SelectEvent,
    Disableable,
};
use recorder::engine::ffmpeg::CodecCaps;
use recorder::app::settings::{encoder_items, Controls};
use recorder::capture::text::grapheme_count;
use recorder::i18n::tr;
use recorder::platform::caps::Capability;

use crate::{
    state::{AppState, Page},
    theme::{self, Tokens},
    widgets::{hinted, page_title, setting_row, toggle, Choice, Opt},
};

/// Longer overlay text is cut when saved (`sanitize_overlay`).
const TEXT_CAP: usize = 120;

/// The dropdowns of the page, in the order of `SPECS`.
#[derive(Clone, Copy)]
enum Drop {
    Engine,
    Codec,
    Quality,
    Fps,
    Encoder,
    WebcamCorner,
    WebcamSize,
    WebcamShape,
    TextCorner,
}

const DROPS: [Drop; 9] = [
    Drop::Engine,
    Drop::Codec,
    Drop::Quality,
    Drop::Fps,
    Drop::Encoder,
    Drop::WebcamCorner,
    Drop::WebcamSize,
    Drop::WebcamShape,
    Drop::TextCorner,
];

/// The Codec list: AV1 only when a GPU trial encode worked (or it is what is saved).
pub(crate) fn codec_labels(caps: CodecCaps, auto: bool, index: i32) -> Vec<SharedString> {
    let first = if caps.software_only && auto { "Automatic (H.264 on CPU)" } else { "HEVC (smaller)" }; // tr
    let mut labels = vec![translated(tr(first)), translated(tr("H.264 (compatible)"))];
    if caps.av1_record || index == 2 {
        labels.push(translated(tr("AV1 (smallest)")));
    }
    labels
}

impl Drop {
    fn labels(self) -> Vec<SharedString> {
        let plain = |labels: &[&'static str]| labels.iter().map(|l| translated(tr(l))).collect();
        let shown = |labels: [Cow<'static, str>; 4]| labels.into_iter().map(translated).collect();
        match self {
            Drop::Engine => plain(&["ffmpeg", "native"]),
            Drop::Codec => codec_labels(CodecCaps::default(), false, 0),
            Drop::Quality => plain(&["Small", "Balanced", "High"]), // tr
            Drop::Fps => plain(&["30", "60"]),
            Drop::Encoder => encoder_items().into_iter().map(|(_, l)| translated(tr(l))).collect(),
            Drop::WebcamCorner | Drop::TextCorner => {
                shown([tr("Top left"), tr("Top right"), tr("Bottom left"), tr("Bottom right")])
            }
            Drop::WebcamSize => [tr("Small"), tr("Medium"), tr("Large")].map(translated).to_vec(),
            Drop::WebcamShape => [tr("Circle"), tr("Rectangle")].map(translated).to_vec(),
        }
    }

    fn get(self, c: &Controls) -> i32 {
        match self {
            Drop::Engine => c.engine_index,
            Drop::Codec => c.codec_index,
            Drop::Quality => c.quality_index,
            Drop::Fps => c.fps_index,
            Drop::Encoder => c.encoder_index,
            Drop::WebcamCorner => c.webcam_corner_index,
            Drop::WebcamSize => c.webcam_size_index,
            Drop::WebcamShape => c.webcam_shape_index,
            Drop::TextCorner => c.overlay_corner_index,
        }
    }

    fn set(self, c: &mut Controls, index: i32) {
        if matches!(self, Drop::Fps) {
            c.fps_picked = true;
        }
        *match self {
            Drop::Engine => &mut c.engine_index,
            Drop::Codec => &mut c.codec_index,
            Drop::Quality => &mut c.quality_index,
            Drop::Fps => &mut c.fps_index,
            Drop::Encoder => &mut c.encoder_index,
            Drop::WebcamCorner => &mut c.webcam_corner_index,
            Drop::WebcamSize => &mut c.webcam_size_index,
            Drop::WebcamShape => &mut c.webcam_shape_index,
            Drop::TextCorner => &mut c.overlay_corner_index,
        } = index;
    }
}

fn translated(text: Cow<'static, str>) -> SharedString {
    text.into_owned().into()
}

/// What locks a section: its capability reason, else the recording or working lock.
fn gate(s: &AppState, cap: Capability) -> Option<SharedString> {
    let reason = s.reasons.get(cap);
    if reason.is_empty() {
        s.lock_hint().map(SharedString::from)
    } else {
        Some(reason.to_owned().into())
    }
}

fn note(text: impl Into<SharedString>, t: &Tokens) -> Div {
    div()
        .text_size(px(13.))
        .text_color(t.muted_foreground)
        .child(text.into())
}

fn section(title: SharedString) -> Div {
    div()
        .flex()
        .flex_col()
        .items_start()
        .gap(px(6.))
        .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
}

pub struct VideoPage {
    state: Entity<AppState>,
    /// Takes the focus when the settings lock, which closes an open dropdown.
    focus: FocusHandle,
    choices: Vec<Choice>,
    text: Entity<InputState>,
    /// The overlay text last pushed into the field, so that typing is not overwritten.
    shown_text: String,
    /// The language the field's placeholder was translated in.
    shown_lang: recorder::i18n::Lang,
    was_locked: bool,
    _subscriptions: Vec<Subscription>,
}

impl VideoPage {
    pub fn new(state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> VideoPage {
        let s = state.read(cx);
        let was_locked = s.locked();
        // text typed in an earlier window and never committed is still in the field
        let typed = s.overlay_draft.clone().unwrap_or_else(|| s.controls.overlay_text.clone());
        let controls = s.controls.clone();
        let choices: Vec<Choice> = DROPS
            .iter()
            .map(|d| Choice::new(d.labels(), d.get(&controls), window, cx))
            .collect();
        let text = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder(translated(tr("Text to show")));
            input.set_value(typed, window, cx);
            input
        });
        let mut subscriptions = vec![
            cx.observe_in(&state, window, Self::follow),
            cx.subscribe_in(&text, window, |this, text, event, window, cx| {
                if matches!(event, InputEvent::Change) {
                    let raw = text.read(cx).value().to_string();
                    this.state.update(cx, |s, _| {
                        if !s.locked() {
                            s.overlay_draft = Some(raw);
                        }
                    });
                }
                if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                    let raw = text.read(cx).value().to_string();
                    let clean = this.state.update(cx, |s, cx| {
                        s.commit_overlay_text(&raw, cx);
                        s.controls.overlay_text.clone()
                    });
                    if !this.state.read(cx).locked() {
                        text.update(cx, |input, cx| input.set_value(clean, window, cx));
                    }
                }
                cx.notify();
            }),
        ];
        for (drop, choice) in DROPS.into_iter().zip(&choices) {
            subscriptions.push(cx.subscribe_in(&choice.state, window, move |this, _, event, _, cx| {
                if let SelectEvent::<SearchableVec<Opt>>::Confirm(Some(index)) = event {
                    let index = *index as i32;
                    this.state.update(cx, |s, cx| {
                        if !s.locked() {
                            s.edit(cx, |c| drop.set(c, index));
                        }
                    });
                }
            }));
        }
        VideoPage {
            state,
            focus: cx.focus_handle(),
            choices,
            text,
            shown_text: controls.overlay_text,
            shown_lang: recorder::i18n::lang(),
            was_locked,
            _subscriptions: subscriptions,
        }
    }

    fn follow(&mut self, state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) {
        let s = state.read(cx);
        let (text, locked, shown) = (s.controls.overlay_text.clone(), s.locked(), s.showing(Page::Video));
        let typing = self.text.focus_handle(cx).is_focused(window);
        if text != self.shown_text {
            self.shown_text = text.clone();
            self.text.update(cx, |input, cx| input.set_value(text, window, cx));
        }
        let language = recorder::i18n::lang();
        if language != self.shown_lang {
            self.shown_lang = language;
            let placeholder = translated(tr("Text to show"));
            self.text.update(cx, |input, cx| input.set_placeholder(placeholder, window, cx));
        }
        // every page follows the state, only the shown one may move the focus
        if shown && locked && !self.was_locked && !typing {
            window.focus(&self.focus, cx);
        }
        self.was_locked = locked;
        cx.notify();
    }

    fn select(&self, drop: Drop, id: &'static str, hint: Option<SharedString>, enabled: bool) -> impl IntoElement {
        hinted(id, hint, self.choices[drop as usize].render(!enabled))
    }

    fn switch(
        &self,
        id: &'static str,
        label: SharedString,
        on: bool,
        enabled: bool,
        hint: Option<SharedString>,
        set: fn(&mut Controls, bool),
    ) -> impl IntoElement {
        let state = self.state.clone();
        let toggle = toggle(id, on, !enabled, move |on, _, cx| {
            let on = *on;
            state.update(cx, |s, cx| s.edit(cx, |c| set(c, on)));
        })
        .label(label);
        hinted(id, hint, toggle)
    }

    fn mouse(&self, s: &Controls, lock: Option<SharedString>, t: &Tokens) -> Div {
        let can = lock.is_none();
        section(translated(tr("Mouse")))
            .child(self.switch(
                "clicks-switch",
                translated(tr("Show click ripples")),
                s.clicks,
                can,
                lock.clone(),
                |c, on| c.clicks = on,
            ))
            .child(self.switch(
                "highlight",
                translated(tr("Highlight the cursor")),
                s.click_highlight,
                can && s.clicks,
                lock,
                |c, on| c.click_highlight = on,
            ))
            .child(note(
                translated(tr("Overlays add a little desktop work; turn them off for games.")),
                t,
            ))
            .child(note(
                translated(tr("Overlays are recorded in Screen and Area modes")),
                t,
            ))
    }

    fn webcam(&self, state: Entity<AppState>, s: &Controls, lock: Option<SharedString>, present: bool, t: &Tokens) -> Div {
        let can = lock.is_none() && present;
        let hint = lock.or_else(|| (!present).then(|| translated(tr("No camera found"))));
        let compact = |drop: Drop, id: &'static str, width: f32| {
            hinted(id, None, self.choices[drop as usize].render(!can).w(px(width)))
        };
        section(translated(tr("Webcam")))
            .child(self.switch(
                "webcam-switch",
                translated(tr("Show the webcam")),
                s.webcam,
                can,
                hint,
                |c, on| c.webcam = on,
            ))
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(compact(Drop::WebcamCorner, "webcam-corner", 130.))
                    .child(compact(Drop::WebcamSize, "webcam-size", 100.))
                    .child(compact(Drop::WebcamShape, "webcam-shape", 110.)),
            )
            .child(self.switch(
                "mirror",
                translated(tr("Mirror")),
                s.webcam_mirror,
                can,
                None,
                |c, on| c.webcam_mirror = on,
            ))
            .child(
                div().debug_selector(|| "webcam-preview".into()).child(
                    Button::new("webcam-preview")
                        .outline()
                        .h(px(36.))
                        .disabled(!can)
                        .child(translated(tr("Preview 10 s")))
                        .on_click(move |_, _, cx| state.update(cx, |s, cx| s.preview_camera(cx))),
                ),
            )
            .child(note(
                translated(tr(
                    "The camera is on only while recording or previewing. Agents and meetings never use it.",
                )),
                t,
            ))
    }

    fn overlay(&self, s: &Controls, lock: Option<SharedString>, typed: usize, t: &Tokens) -> Div {
        let open = lock.is_none();
        let can = open && s.text_overlay;
        let left = TEXT_CAP.saturating_sub(typed);
        let color = if typed > TEXT_CAP {
            t.destructive
        } else {
            t.muted_foreground
        };
        section(translated(tr("Text")))
            .child(self.switch(
                "text-switch",
                translated(tr("Show text on the recording")),
                s.text_overlay,
                open,
                lock.clone(),
                |c, on| c.text_overlay = on,
            ))
            .child(
                div()
                    .flex()
                    .w_full()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        hinted(
                            "text-field",
                            lock.clone(),
                            div()
                                .debug_selector(|| "overlay-text".into())
                                .child(Input::new(&self.text).disabled(!can).h(px(36.))),
                        )
                        // a column stretches the box inside to the row; in a row it shrinks to nothing
                        .flex_col()
                        .flex_1()
                        .min_w_0(),
                    )
                    .child(
                        div()
                            .debug_selector(move || format!("chars-left-{left}"))
                            .text_size(px(13.))
                            .text_color(color)
                            .child(left.to_string()),
                    ),
            )
            .child(self.select(Drop::TextCorner, "text-corner", lock.clone(), can))
            .child(self.switch(
                "clock",
                translated(tr("Show the time")),
                s.overlay_clock,
                can,
                lock,
                |c, on| c.overlay_clock = on,
            ))
    }
}

impl Render for VideoPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme::current(cx);
        let controls = self.state.read(cx).controls.clone();
        for (drop, choice) in DROPS.into_iter().zip(&self.choices) {
            let labels = match drop {
                Drop::Codec => {
                    let s = self.state.read(cx);
                    codec_labels(s.codec_caps, s.codec_auto(), controls.codec_index)
                }
                _ => drop.labels(),
            };
            choice.sync(labels, drop.get(&controls), window, cx);
        }
        let typed = grapheme_count(&self.text.read(cx).value());
        let s = self.state.read(cx);
        let lock = s.lock_hint().map(SharedString::from);
        let open = lock.is_none();
        let engine_reason = s.reasons.get(Capability::NativeEngine).to_owned();
        let encoder_line: SharedString = if s.encoder_line.is_empty() {
            tr("Chosen when recording starts").into_owned().into()
        } else {
            s.encoder_line.clone().into()
        };
        let present = s.camera_present;
        let mouse_lock = gate(s, Capability::MouseOverlay);
        let webcam_lock = gate(s, Capability::WebcamBubble);
        let text_lock = gate(s, Capability::TextOverlay);

        let row = |label: String, drop: Drop, id: &'static str| {
            setting_row(label, self.select(drop, id, lock.clone(), open))
        };
        div()
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .gap(px(16.))
            .pr(px(12.))
            .child(page_title(tr("Video").into_owned()))
            .child(setting_row(
                tr("Engine").into_owned(),
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(px(8.))
                    .child(self.select(Drop::Engine, "engine", lock.clone(), open))
                    .children((!engine_reason.is_empty()).then(|| {
                        note(engine_reason, &t)
                            .debug_selector(|| "engine-reason".into())
                            .flex_1()
                            .min_w_0()
                    })),
            ))
            .child(row(tr("Codec").into_owned(), Drop::Codec, "codec"))
            .child(row(tr("Quality").into_owned(), Drop::Quality, "quality"))
            .child(row(tr("Frame rate").into_owned(), Drop::Fps, "fps"))
            .child(row(tr("Encoder").into_owned(), Drop::Encoder, "encoder"))
            .child(setting_row(tr("Encoder in use").into_owned(), note(encoder_line, &t)))
            .child(self.mouse(&controls, mouse_lock, &t))
            .child(self.webcam(self.state.clone(), &controls, webcam_lock, present, &t))
            .child(self.overlay(&controls, text_lock, typed, &t))
            .child(div().debug_selector(|| "page-bottom".into()).h(px(1.)).flex_none())
    }
}
