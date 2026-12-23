//! Toolbar row (`ui/app.slint`): mode segments, input toggles, pause, REC, screenshot.

use gpui::{
    div, prelude::FluentBuilder as _, px, svg, App, ClickEvent, Div, Entity, FontWeight, Hsla, InteractiveElement,
    IntoElement, ParentElement, SharedString, StatefulInteractiveElement, Styled, Window,
};
use recorder::app::record::{pause_toggle, toggle};
use recorder::app::settings::{toggle_mic, toggle_speaker};
use recorder::i18n::tr;
use recorder::platform::caps::Capability;

use crate::{
    assets::Icon,
    host::with_host,
    state::AppState,
    theme::{self, Tokens},
    widgets::hinted,
};

/// `ui/components/seg-item.slint`; a reason greys the cell and is its hint.
#[allow(clippy::too_many_arguments)]
fn segment(
    id: &'static str,
    icon: Icon,
    text: Option<SharedString>,
    mode: Option<i32>,
    selected: bool,
    reason: &str,
    state: &Entity<AppState>,
    t: &Tokens,
) -> impl IntoElement {
    let usable = reason.is_empty();
    let color = if selected { t.background } else { t.muted_foreground };
    let (on, hover, ring) = (t.foreground, t.surface_2, t.ring);
    let state = state.clone();
    let cell = div()
        .id(id)
        .flex()
        .justify_center()
        .items_center()
        .gap(px(8.))
        // 12 and the 2 px focus ring: the four segments must fit their 262 px
        .px(px(12.))
        .h(px(36.))
        .w_full()
        .rounded(theme::RADIUS_MD)
        .border_2()
        .border_color(gpui::transparent_black())
        .when(selected, |d| d.bg(on))
        .when(!usable, |d| d.opacity(0.4))
        .when(usable, |d| {
            d.cursor_pointer()
                .tab_index(0)
                .focus_visible(move |d| d.border_color(ring))
                .when(!selected, |d| d.hover(move |d| d.bg(hover)))
                .on_click(move |_, _, cx| state.update(cx, |s, cx| s.pick_mode(mode.unwrap_or(s.last_screen_mode), cx)))
        })
        .child(svg().path(icon.path()).size(px(18.)).flex_none().text_color(color))
        .when_some(text, |d, text| {
            let selector = format!("seg-text-{text}");
            d.child(
                div()
                    .debug_selector(move || selector)
                    .text_size(px(15.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(color)
                    .child(text),
            )
        });
    let hint = (!usable).then(|| SharedString::from(reason.to_owned()));
    hinted(id, hint, cell)
}

/// `ui/components/icon-toggle.slint`; `hint` explains why it is disabled, `flip` is absent then.
fn icon_toggle(
    id: &'static str,
    icon: Icon,
    on: bool,
    hint: Option<SharedString>,
    flip: fn(&mut recorder::app::settings::Controls),
    state: &Entity<AppState>,
    t: &Tokens,
) -> impl IntoElement {
    let enabled = hint.is_none();
    let color = if on { t.foreground } else { t.muted_foreground };
    let (bg, hover, ring) = (t.surface_3, t.surface_1, t.ring);
    let state = state.clone();
    let button = square(40.)
        .id(id)
        .border_1()
        .border_color(t.border_hairline)
        .when(on, |d| d.bg(bg))
        .when(!enabled, |d| d.opacity(0.4))
        .when(enabled, |d| {
            d.cursor_pointer()
                .tab_index(0)
                .focus_visible(move |d| d.border_color(ring))
                .when(!on, |d| d.hover(move |d| d.bg(hover)))
                .on_click(move |_, _, cx| state.update(cx, |s, cx| s.edit(cx, flip)))
        })
        .child(svg().path(icon.path()).size(px(18.)).text_color(color));
    hinted(id, hint, button)
}

fn square(side: f32) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(side))
        .rounded(theme::RADIUS_MD)
}

/// Pause and screenshot: ghost icon buttons.
fn ghost(
    id: &'static str,
    icon: Icon,
    enabled: bool,
    t: &Tokens,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let (hover, ring) = (t.surface_1, t.ring);
    square(36.)
        .id(id)
        .debug_selector(move || id.into())
        .border_2()
        .border_color(gpui::transparent_black())
        .when(!enabled, |d| d.opacity(0.4))
        .when(enabled, |d| {
            d.cursor_pointer()
                .tab_index(0)
                .focus_visible(move |d| d.border_color(ring))
                .hover(move |d| d.bg(hover))
                .on_click(click)
        })
        .child(svg().path(icon.path()).size(px(18.)).text_color(t.muted_foreground))
}

/// The round record button, the same red in both themes.
fn record_button(state: &Entity<AppState>, s: &AppState, t: &Tokens) -> impl IntoElement {
    let (rec, ring) = (t.rec, t.ring);
    let mut darker = Hsla::from(rec);
    darker.l *= 0.9;
    let state = state.clone();
    let busy = s.busy;
    square(48.)
        .id("rec")
        .debug_selector(|| "rec".into())
        .rounded(px(24.))
        .bg(rec)
        .border_2()
        .border_color(rec)
        .when(busy, |d| d.opacity(0.5))
        .when(!busy, |d| {
            d.cursor_pointer()
                .tab_index(0)
                .focus_visible(move |d| d.border_color(ring))
                .hover(move |d| d.bg(darker))
                .on_click(move |_, _, cx| with_host(&state, cx, |h, c| toggle(h, c)))
        })
        .text_size(px(13.))
        .font_weight(FontWeight::EXTRA_BOLD)
        .text_color(t.on_accent)
        .child(if s.recording { "STOP" } else { "REC" })
}

pub fn toolbar(state: &Entity<AppState>, s: &AppState, t: &Tokens) -> impl IntoElement {
    let c = &s.controls;
    let mode = c.record_mode;
    let lock: Option<SharedString> = s.lock_hint().map(SharedString::from);
    // the capability reason wins over the lock, the lock over everything else
    let gated = |cap: Capability| -> Option<SharedString> {
        let reason = s.reasons.get(cap);
        if reason.is_empty() {
            lock.clone()
        } else {
            Some(reason.to_owned().into())
        }
    };
    let webcam = gated(Capability::WebcamBubble)
        .or_else(|| (!s.camera_present).then(|| tr("No camera found").into_owned().into()));
    let audio = if mode == 3 {
        Some(tr("Device mode records the device's audio").into_owned().into())
    } else {
        lock.clone()
    };

    let segments = div()
        .flex()
        .flex_none()
        .items_center()
        .w(px(262.))
        .h(px(42.))
        .p(px(2.))
        .rounded(theme::RADIUS_LG)
        .border_1()
        .border_color(t.border_hairline)
        .child(div().flex_grow(1.).flex_shrink_0().child(segment(
            "seg-screen",
            Icon::Monitor,
            Some(tr("Screen").into_owned().into()),
            None,
            mode <= 2,
            "",
            state,
            t,
        )))
        .children(
            [
                ("seg-hdmi", Icon::HdmiPort, 3, s.reasons.get(Capability::DeviceCapture)),
                ("seg-game", Icon::Gamepad2, 4, s.reasons.get(Capability::GameLibrary)),
                ("seg-audio", Icon::AudioLines, 5, ""),
            ]
            .map(|(id, icon, to, reason)| {
                div()
                    .flex_none()
                    .child(segment(id, icon, None, Some(to), mode == to, reason, state, t))
            }),
        );

    let (pause_state, shot_state) = (state.clone(), state.clone());
    let pause_icon = if s.paused { Icon::Play } else { Icon::Pause };
    div()
        .debug_selector(|| "toolbar".into())
        .flex()
        .flex_none()
        .items_center()
        .gap(px(1.))
        .h(px(64.))
        .px(px(6.))
        .child(segments)
        .child(div().w(px(1.)).h(px(24.)).mx(px(1.)).flex_none().bg(t.border_hairline))
        .child(icon_toggle(
            "webcam",
            Icon::Webcam,
            c.webcam,
            webcam,
            |c| c.webcam = !c.webcam,
            state,
            t,
        ))
        .child(icon_toggle(
            "speaker",
            Icon::Volume2,
            c.audio_index == 1 || c.audio_index == 3,
            audio.clone(),
            |c| c.audio_index = toggle_speaker(c.audio_index),
            state,
            t,
        ))
        .child(icon_toggle(
            "mic",
            Icon::Mic,
            c.audio_index == 2 || c.audio_index == 3,
            audio,
            |c| c.audio_index = toggle_mic(c.audio_index),
            state,
            t,
        ))
        .child(icon_toggle(
            "clicks",
            Icon::MousePointerClick,
            c.clicks,
            gated(Capability::MouseOverlay),
            |c| c.clicks = !c.clicks,
            state,
            t,
        ))
        .child(icon_toggle(
            "text",
            Icon::Type,
            c.text_overlay,
            gated(Capability::TextOverlay),
            |c| c.text_overlay = !c.text_overlay,
            state,
            t,
        ))
        .child(div().flex_1())
        .child(ghost("pause", pause_icon, s.recording && !s.busy, t, move |_, _, cx| {
            with_host(&pause_state, cx, |h, c| {
                let _ = pause_toggle(h, c); // the status line says why not
            })
        }))
        .child(record_button(state, s, t))
        .child(ghost("shot", Icon::Camera, true, t, move |event, _, cx| {
            let region = event.modifiers().shift;
            with_host(&shot_state, cx, |h, _| h.take_shot(region))
        }))
}
