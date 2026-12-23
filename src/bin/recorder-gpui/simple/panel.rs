//! The Simple panel: toggles and gear, a status line and target chip, the mode words and the record row.

use std::{path::PathBuf, time::Duration};

use gpui::{
    div, prelude::FluentBuilder as _, px, svg, AnyElement, App, ClickEvent, Context, Div, Entity,
    FocusHandle, FontWeight, InteractiveElement, IntoElement, KeyDownEvent, ParentElement, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Subscription, Task, Window,
};
use gpui_component::{
    button::Button,
    menu::{DropdownMenu as _, PopupMenuItem},
    tooltip::Tooltip,
    Sizable as _,
};
use recorder::app::{
    record::{pause_toggle, toggle},
    simple,
};
use recorder::i18n::{tr, tr_known, trf};
use recorder::platform::{caps::Capability, volume::free_bytes};
use recorder::settings::{RecordMode, Settings, SimpleMode, Toggles};

use crate::{
    assets::Icon,
    host::{self, with_host},
    modal::{act, button, Look},
    shutter::shutter,
    simple::gear,
    finished::newest_file,
    state::AppState,
    theme::{self, Tokens},
    widgets::hinted,
};

const MODES: [SimpleMode; 3] = [SimpleMode::Test, SimpleMode::Meeting, SimpleMode::Audio];
const WORDS: [&str; 3] = ["Test", "Meeting", "Audio"]; // tr
const WORD_IDS: [&str; 3] = ["simple-mode-test", "simple-mode-meeting", "simple-mode-audio"];

/// What lives as long as the panel is drawn: the mode words' focus and the free space reader.
struct Local {
    modes: FocusHandle,
    /// The save folder and the lock; a change reads the free space again.
    key: (String, bool),
    _poll: Task<()>,
    _observe: Subscription,
}

impl Local {
    fn new(state: Entity<AppState>, cx: &mut Context<Local>) -> Local {
        let observe = cx.observe(&state, |this: &mut Local, state, cx| {
            let s = state.read(cx);
            let key = (s.controls.out_dir.clone(), s.locked());
            if this.key != key {
                this.key = key;
                read_free(&state, cx);
            }
            cx.notify();
        });
        let key = {
            let s = state.read(cx);
            (s.controls.out_dir.clone(), s.locked())
        };
        let poll = cx.spawn(async move |_, cx| loop {
            cx.update(|cx| read_free(&state, cx));
            cx.background_executor().timer(Duration::from_secs(30)).await;
        });
        Local { modes: cx.focus_handle().tab_stop(true), key, _poll: poll, _observe: observe }
    }
}

/// Reads the free space of the save folder off the UI thread; never while recording.
fn read_free(state: &Entity<AppState>, cx: &mut App) {
    let s = state.read(cx);
    if s.locked() {
        return;
    }
    let dir = PathBuf::from(&s.controls.out_dir);
    let saved = s.settings().output_dir;
    // the folder may not exist yet: ask about its nearest parent
    let free = cx
        .background_executor()
        .spawn(async move { (dir.ancestors().find_map(free_bytes), newest_file(&saved).is_some()) });
    let state = state.downgrade();
    cx.spawn(async move |cx| {
        let (free, has_last) = free.await;
        let _ = state.update(cx, |s, cx| {
            if (s.simple_free, s.simple_has_last) != (free, has_last) {
                (s.simple_free, s.simple_has_last) = (free, has_last);
                cx.notify();
            }
        });
    })
    .detach();
}

/// A change of the Simple choices: copied to the live settings and saved. Nothing changes while locked.
fn choose(state: &Entity<AppState>, cx: &mut App, f: impl FnOnce(&mut Settings)) {
    state.update(cx, |s, cx| {
        if s.locked() {
            return;
        }
        let mode = s.store.stash.simple_mode;
        f(&mut s.store.stash);
        // the message was about the mode left behind
        if s.store.stash.simple_mode != mode {
            s.put_ready();
        }
        s.apply_simple(cx);
        if let Err(e) = s.persist() {
            s.put_status(e);
        }
        cx.notify();
    });
}

fn with_tooltip(d: Stateful<Div>, tip: SharedString) -> Stateful<Div> {
    d.tooltip(move |window, cx| {
        let tip = tip.clone();
        Tooltip::element(move |_, _| div().max_w(px(280.)).child(tip.clone())).build(window, cx)
    })
}

/// A square icon button with a tooltip; `selector` names it for tests.
#[allow(clippy::too_many_arguments)]
fn icon_button(
    selector: &'static str,
    icon: Icon,
    enabled: bool,
    mark: Option<&'static str>,
    tip: SharedString,
    t: &Tokens,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let (ring, hover) = (t.ring, t.surface_1);
    let glyph = svg().path(icon.path()).size(px(18.)).text_color(t.foreground);
    let face = div()
        .id((selector, 0usize))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(36.))
        .rounded(theme::RADIUS_MD)
        .border_2()
        .border_color(gpui::transparent_black())
        .when(!enabled, |d| d.opacity(0.4))
        .when(enabled, |d| {
            d.tab_index(0)
                .cursor_pointer()
                .hover(move |d| d.bg(hover))
                .focus_visible(move |d| d.border_color(ring))
                .on_click(click)
        })
        .child(div().when_some(mark, |d, mark| d.debug_selector(move || mark.into())).child(glyph));
    hinted(selector, Some(tip), face)
}

/// Mic, sound and webcam of the current mode, and the gear.
fn top_row(state: &Entity<AppState>, s: &AppState, t: &Tokens) -> Div {
    let mode = s.store.stash.simple_mode;
    let on = s.store.stash.simple_toggles[mode as usize].clone();
    let lock: Option<SharedString> = s.lock_hint().map(|why| tr_known(why).into_owned().into());
    type Flip = fn(&mut Toggles);
    let toggle_button = |selector, value: bool, icons: (Icon, Icon), marks: (&'static str, &'static str), name: SharedString, why: Option<SharedString>, flip: Flip| {
        let state = state.clone();
        let (icon, mark) = if value { (icons.0, marks.0) } else { (icons.1, marks.1) };
        let enabled = why.is_none();
        icon_button(selector, icon, enabled, Some(mark), why.unwrap_or(name), t, move |_, _, cx| {
            choose(&state, cx, |s| flip(&mut s.simple_toggles[s.simple_mode as usize]))
        })
    };
    let webcam_offered = mode != SimpleMode::Audio && s.reasons.get(Capability::WebcamBubble).is_empty();
    let no_camera = (!s.camera_present).then(|| SharedString::from(tr("No camera found").into_owned()));
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(4.))
        .child(toggle_button(
            "simple-mic",
            on.mic,
            (Icon::Mic, Icon::MicOff),
            ("simple-mic-on", "simple-mic-off"),
            tr("Microphone").into_owned().into(),
            lock.clone(),
            |t| t.mic = !t.mic,
        ))
        .child(toggle_button(
            "simple-sound",
            on.sound,
            (Icon::Volume2, Icon::VolumeX),
            ("simple-sound-on", "simple-sound-off"),
            tr("System sound").into_owned().into(),
            lock.clone(),
            |t| t.sound = !t.sound,
        ))
        .children(webcam_offered.then(|| {
            toggle_button(
                "simple-webcam",
                on.webcam,
                (Icon::Webcam, Icon::VideoOff),
                ("simple-webcam-on", "simple-webcam-off"),
                tr("Webcam").into_owned().into(),
                lock.clone().or(no_camera),
                |t| t.webcam = !t.webcam,
            )
        }))
        .child(div().flex_1())
        .child(gear::button(state, s, t))
}

/// Free space, or the time and size while recording.
fn status_line(s: &AppState, t: &Tokens) -> Div {
    let (selector, text) = if s.recording {
        ("simple-status-time", format!("{}  ·  {} MB", s.elapsed, s.file_size))
    } else {
        let free = s.simple_free.map(|b| trf("{0} GB free", &[&format!("{:.1}", b as f64 / (1u64 << 30) as f64)]));
        ("simple-status-free", free.unwrap_or_default())
    };
    div()
        .debug_selector(|| "simple-status".into())
        .flex_none()
        .h(px(18.))
        .text_size(px(13.))
        .text_color(t.muted_foreground)
        .child(div().debug_selector(move || selector.into()).child(text))
}

fn target_name(m: RecordMode) -> (&'static str, SharedString) {
    let (selector, name) = match m {
        RecordMode::Window => ("simple-target-Window", tr("Window")),
        RecordMode::Area => ("simple-target-Area", tr("Area")),
        _ => ("simple-target-Fullscreen", tr("Screen")),
    };
    (selector, name.into_owned().into())
}

/// Picking Window or Area opens the window picker or the area selector.
fn pick_target(state: &Entity<AppState>, target: RecordMode, cx: &mut App) {
    if state.read(cx).locked() {
        return;
    }
    choose(state, cx, |s| s.simple_target = target);
    state.update(cx, |s, _| match target {
        RecordMode::Window => s.open_picker(),
        RecordMode::Area => host::pick_area(s, None),
        _ => {}
    });
}

/// What to record; one choice is a plain label.
fn target_chip(state: &Entity<AppState>, s: &AppState, t: &Tokens) -> Div {
    let targets = simple::targets(s.support);
    let saved = s.store.stash.simple_target;
    let current = if targets.contains(&saved) { saved } else { RecordMode::Fullscreen };
    let label = target_name(current).1;
    let chip = div().debug_selector(|| "simple-target".into()).flex_none();
    if targets.len() < 2 {
        return chip.text_size(px(13.)).child(label);
    }
    let (state, locked, muted) = (state.clone(), s.locked(), t.muted_foreground);
    chip.child(
        Button::new("simple-target-button")
            .small()
            .label(label)
            .dropdown_caret(true)
            .text_color(if locked { muted } else { t.foreground })
            .dropdown_menu(move |mut menu, _, _| {
                for &target in &targets {
                    let state = state.clone();
                    let item = PopupMenuItem::element(move |_, _| {
                        let (selector, name) = target_name(target);
                        div().debug_selector(move || selector.into()).child(name)
                    });
                    menu = menu.item(item.disabled(locked).on_click(move |_, _, cx| pick_target(&state, target, cx)));
                }
                menu
            }),
    )
}

/// The mode words: one Tab stop, Left and Right move and wrap.
fn mode_words(state: &Entity<AppState>, s: &AppState, focus: &FocusHandle, t: &Tokens) -> Div {
    let (current, locked) = (s.store.stash.simple_mode, s.locked());
    let keys = state.clone();
    let ring = t.ring;
    let words = MODES.map(|mode| {
        let (selector, name) = (WORD_IDS[mode as usize], WORDS[mode as usize]);
        let active = mode == current;
        let (state, focus) = (state.clone(), focus.clone());
        let name: SharedString = tr(name).into_owned().into();
        let word = div()
            .id(selector)
            .debug_selector(move || selector.into())
            .flex_1()
            .min_w_0()
            .px(px(8.))
            .h_full()
            .flex()
            .items_center()
            .justify_center()
            .rounded(theme::RADIUS_MD)
            .text_size(px(14.))
            .font_weight(if active { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
            .text_color(if active { t.foreground } else { t.muted_foreground })
            .when(active, |d| d.bg(t.muted))
            .when(!locked, |d| {
                d.cursor_pointer().on_click(move |_, window, cx| {
                    window.focus(&focus, cx);
                    choose(&state, cx, |s| s.simple_mode = mode);
                })
            })
            .child(div().truncate().child(name.clone()));
        with_tooltip(word, name)
    });
    div()
        .debug_selector(|| "simple-modes".into())
        .track_focus(focus)
        .on_key_down(move |event: &KeyDownEvent, _, cx| {
            let step = match event.keystroke.key.as_str() {
                "left" => MODES.len() - 1,
                "right" => 1,
                _ => return,
            };
            let at = keys.read(cx).store.stash.simple_mode as usize;
            choose(&keys, cx, |s| s.simple_mode = MODES[(at + step) % MODES.len()]);
        })
        .flex()
        .flex_none()
        .gap(px(4.))
        .h(px(36.))
        .p(px(2.))
        .border_2()
        .border_color(gpui::transparent_black())
        .focus_visible(move |d| d.border_color(ring))
        .rounded(theme::RADIUS_LG)
        .children(words)
}

/// Last shot (Pause while recording), the record button, screenshot.
fn record_row(state: &Entity<AppState>, s: &AppState, t: &Tokens, refused: bool, reduce_motion: bool) -> Div {
    let (left, rec, shot) = (state.clone(), state.clone(), state.clone());
    let left = if s.recording {
        let (icon, tip) = if s.paused { (Icon::Play, tr("Resume")) } else { (Icon::Pause, tr("Pause")) };
        icon_button("simple-pause", icon, !s.busy, None, tip.into_owned().into(), t, move |_, _, cx| {
            with_host(&left, cx, |h, c| {
                let _ = pause_toggle(h, c); // the status line says why not
            })
        })
        .into_any_element()
    } else {
        let tip = tr("Last recording").into_owned().into();
        icon_button("simple-last", Icon::Film, !s.busy && (s.simple_has_last || s.newest.is_some()), None, tip, t, move |_, _, cx| {
            left.update(cx, |s, cx| s.open_last(cx))
        })
        .into_any_element()
    };
    let enabled = !s.busy && (s.recording || !refused);
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_between()
        .px(px(16.))
        .child(left)
        .child(shutter(s.recording, enabled, t, reduce_motion, move |_, _, cx| with_host(&rec, cx, |h, c| toggle(h, c))))
        .child(icon_button("simple-shot", Icon::Camera, true, None, tr("Screenshot").into_owned().into(), t, move |e, _, cx| {
            let region = e.modifiers().shift;
            with_host(&shot, cx, |h, _| h.take_shot(region))
        }))
}

/// The status message when it says more than "Ready": Simple has no status row.
pub(crate) fn status_note(s: &AppState, t: &Tokens) -> Option<Stateful<Div>> {
    let ready = recorder::i18n::tr_parts(&recorder::app::errlog::startup_status(None, None));
    if s.status.is_empty() || s.status.as_ref() == ready.as_str() {
        return None;
    }
    let line = div()
        .id("simple-note")
        .debug_selector(|| "simple-note".into())
        .flex_none()
        .w_full()
        .text_center()
        .text_size(px(13.))
        .text_color(t.muted_foreground)
        .child(div().line_clamp(3).text_ellipsis().child(s.status.clone()));
    Some(with_tooltip(line, s.status.clone()))
}

fn old_layout_line(state: &Entity<AppState>, s: &AppState, t: &Tokens) -> Option<Div> {
    (!s.first_run && !s.store.stash.advanced_hint_seen).then(|| {
        let state = state.clone();
        let dismiss = act(move |_, cx| state.update(cx, |s, cx| s.dismiss_advanced_hint(cx)));
        div()
            .debug_selector(|| "simple-advanced-line".into())
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .text_size(px(13.))
            .text_color(t.muted_foreground)
            .child(div().flex_1().min_w_0().child(tr("The old layout is under Advanced mode.").into_owned()))
            .child(button("simple-advanced-dismiss", tr("Dismiss").into_owned(), Look::Outline, true, None, t, dismiss))
    })
}

pub fn panel(state: &Entity<AppState>, t: &Tokens, window: &mut Window, cx: &mut App) -> AnyElement {
    let local = {
        let state = state.clone();
        window.use_keyed_state("simple-panel", cx, move |_, cx| Local::new(state, cx))
    };
    let modes = local.read(cx).modes.clone();
    let reduce_motion = cx.reduce_motion();
    let s = state.read(cx);
    let mode = s.store.stash.simple_mode;
    let refusal = simple::record_refusal(mode, s.store.stash.simple_toggles[mode as usize].clone());
    let (selector, text) = match refusal {
        Some(why) => ("simple-refusal", why),
        None => ("simple-hint", simple::hint(mode)),
    };
    let text: SharedString = tr_known(text).into_owned().into();
    let under = with_tooltip(
        div()
            .id("simple-under")
            .debug_selector(move || selector.into())
            .flex_none()
            .w_full()
            .text_center()
            .text_size(px(13.))
            .text_color(t.muted_foreground)
            // room for two lines whatever the text, so the mode words above do not move under the pointer
            .line_height(px(18.))
            .min_h(px(36.))
            .child(div().line_clamp(3).text_ellipsis().child(text.clone())),
        text,
    );
    let custom = simple::custom_settings(&s.settings()).then(|| {
        div()
            .debug_selector(|| "simple-custom".into())
            .flex_none()
            .px(px(8.))
            .rounded_full()
            .border_1()
            .border_color(t.border_hairline)
            .text_size(px(12.))
            .text_color(t.muted_foreground)
            .child(tr("Custom settings").into_owned())
    });
    let middle = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .overflow_hidden()
        .items_center()
        .justify_center()
        .gap(px(8.))
        .child(status_line(s, t))
        .children((mode != SimpleMode::Audio).then(|| target_chip(state, s, t)))
        .children(custom)
        .children(status_note(s, t));
    div()
        .debug_selector(|| "simple-panel".into())
        .size_full()
        .flex()
        .flex_col()
        .gap(px(8.))
        .p(px(12.))
        .child(top_row(state, s, t))
        .child(middle)
        .child(mode_words(state, s, &modes, t))
        .child(record_row(state, s, t, refusal.is_some(), reduce_motion))
        .child(under)
        .children(old_layout_line(state, s, t))
        .into_any_element()
}
