//! The adjustments panel (`ui/pages/editor-adjust.slint`, with its slider and folding section).

use recorder::i18n::{tr};
use std::{cell::Cell, rc::Rc};

use gpui::{
    canvas, div, prelude::FluentBuilder as _, px, relative, App, Bounds, Context, Entity, FocusHandle, FontWeight,
    InteractiveElement, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    ParentElement, Pixels, Render, SharedString, StatefulInteractiveElement as _, Styled, Window,
};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    Disableable, IconName, Sizable,
};
use recorder::app::editor::Edit;
use recorder::editor::adjust::Adjustments;
use recorder::editor::adjust_ui::{self, Section, ADJ_FIELDS};

use crate::{assets::Icon, state::AppState, theme};

/// The thumb's width; the track runs between its centres at both ends.
const THUMB: f32 = 16.;

/// The whole number at `x` (from the slider's left edge) of a slider `width` wide.
pub fn slider_value(x: f32, width: f32, min: i32, max: i32) -> i32 {
    let ratio = ((x - THUMB / 2.) / (width - THUMB).max(1.)).clamp(0., 1.);
    min + (ratio * (max - min) as f32).round() as i32
}

/// Where the thumb's centre sits along the track (0..1).
fn ratio(value: i32, min: i32, max: i32) -> f32 {
    ((value - min) as f32 / (max - min).max(1) as f32).clamp(0., 1.)
}

/// What a key does to a slider: a new value, `None` for "reset to 0", nothing for any other key.
fn key_value(key: &str, shift: bool, value: i32, min: i32, max: i32) -> Option<Option<i32>> {
    let step = if shift { 10 } else { 1 };
    match key {
        "right" | "up" => Some(Some((value + step).min(max))),
        "left" | "down" => Some(Some((value - step).max(min))),
        "home" => Some(Some(min)),
        "end" => Some(Some(max)),
        "0" => Some(None),
        _ => None,
    }
}

/// gpui-component scrolls its scroll areas to the keyboard focus only for its own controls: the focus of a control of
/// ours sits inside an unseen button the size of the parent (which must be `relative`), so that it gets those bounds.
pub(super) fn focus_target(id: impl Into<gpui::ElementId>, focus: Option<&FocusHandle>) -> impl IntoElement {
    let inner = div().size_full();
    let inner = match focus {
        Some(focus) => inner.track_focus(focus),
        None => inner,
    };
    Button::new(id)
        .tab_stop(false)
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .opacity(0.)
        .child(inner)
}

/// A card of the side column.
pub(super) fn card(cx: &App) -> gpui::Div {
    let t = theme::current(cx);
    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .p(px(10.))
        .bg(t.card)
        .border_1()
        .border_color(t.border_hairline)
        .rounded(theme::RADIUS_LG)
}

/// The header of a folding group (`ui/components/accordion-section.slint`): the name, an optional reset button and the
/// chevron. A click on the name or the chevron calls `toggle`.
pub(super) fn section_header(
    id: &'static str,
    title: &'static str,
    open: bool,
    reset: Option<Button>,
    toggle: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let toggle = Rc::new(toggle);
    let other = toggle.clone();
    div()
        .h(px(28.))
        .flex()
        .items_center()
        .gap(px(2.))
        .child(
            div()
                .id(id)
                .flex_1()
                .min_w_0()
                .truncate()
                .cursor_pointer()
                .text_size(px(14.))
                .font_weight(FontWeight::SEMIBOLD)
                .on_click(move |_, window, cx| toggle(window, cx))
                .child(title),
        )
        .children(reset)
        .child(
            div().debug_selector(move || format!("fold-{id}")).child(
                Button::new(SharedString::from(format!("fold-{id}")))
                    .ghost()
                    .xsmall()
                    .icon(if open {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .on_click(move |_, window, cx| other(window, cx)),
            ),
        )
}

/// One row: the label and number, the slider under them.
pub struct AdjSlider {
    /// Its row in `ADJ_FIELDS`.
    index: usize,
    focus: FocusHandle,
    /// Where the slider was last drawn.
    track: Rc<Cell<Bounds<Pixels>>>,
}

/// The sliders.
pub struct AdjustPanel {
    state: Entity<AppState>,
    rows: Vec<AdjSlider>,
    open: [bool; 3],
    /// The slider the pointer holds.
    dragging: Option<usize>,
}

/// Stores `value` for the slider `name`: an edit only when the whole number differs.
fn commit(state: &Entity<AppState>, name: &'static str, value: i32, cx: &mut App) {
    state.update(cx, |s, cx| {
        if s.ed.export.view.exporting {
            return;
        }
        let Some(mut adj) = s.ed.editor.session.as_ref().map(|s| s.adjust.clone()) else {
            return;
        };
        let before = adj.clone();
        adjust_ui::set(&mut adj, name, value);
        if adj != before {
            s.edit_session(Edit::Adjust(adj), cx);
        }
    });
}

/// `target`: `"all"`, a section id or a slider's name.
fn reset(state: &Entity<AppState>, target: &'static str, cx: &mut App) {
    state.update(cx, |s, cx| {
        let Some(before) = s.ed.editor.session.as_ref().map(|s| s.adjust.clone()) else {
            return;
        };
        let mut after = before.clone();
        adjust_ui::reset(&mut after, target);
        if after != before {
            s.edit_session(Edit::ResetAdjust(target.into()), cx);
        }
    });
}

impl AdjustPanel {
    pub fn new(state: Entity<AppState>, _: &mut Window, cx: &mut Context<Self>) -> AdjustPanel {
        let rows = (0..ADJ_FIELDS.len())
            .map(|index| AdjSlider {
                index,
                focus: cx.focus_handle().tab_stop(true),
                track: Rc::default(),
            })
            .collect();
        AdjustPanel {
            state,
            rows,
            open: [true; 3],
            dragging: None,
        }
    }

    /// The pointer is at `x` (window coordinates) while it holds slider `index`.
    fn drag_to(&mut self, index: usize, x: Pixels, cx: &mut Context<Self>) {
        let (name, _, min, max, _) = ADJ_FIELDS[index];
        let track = self.rows[index].track.get();
        let value = slider_value(f32::from(x - track.left()), f32::from(track.size.width), min, max);
        commit(&self.state, name, value, cx);
    }

    fn row(
        &self,
        row: &AdjSlider,
        adj: &Adjustments,
        enabled: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let t = theme::current(cx);
        let index = row.index;
        let (name, label, min, max, _) = ADJ_FIELDS[index];
        let label = recorder::i18n::tr_known(label).into_owned();
        let value = adjust_ui::get(adj, name).unwrap_or(0);
        let text = if min < 0 && value > 0 {
            format!("+{value}")
        } else {
            value.to_string()
        };
        let (at, zero) = (ratio(value, min, max), ratio(0, min, max));
        let ring = row.focus.is_focused(window) && window.last_input_was_keyboard();
        let focus = row.focus.clone();
        let (measured, panel) = (row.track.clone(), cx.entity());

        let listen = canvas(
            move |bounds, _, _| measured.set(bounds),
            move |_, _, window, _| {
                let moved = panel.clone();
                window.on_mouse_event(move |e: &MouseMoveEvent, _, _, cx| {
                    moved.update(cx, |this, cx| {
                        if this.dragging != Some(index) {
                        } else if e.pressed_button == Some(MouseButton::Left) {
                            this.drag_to(index, e.position.x, cx);
                        } else {
                            this.dragging = None; // released outside the window
                        }
                    });
                });
                window.on_mouse_event(move |_: &MouseUpEvent, _, _, cx| {
                    panel.update(cx, |this, _| {
                        if this.dragging == Some(index) {
                            this.dragging = None;
                        }
                    });
                });
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();

        let slider = div()
            .debug_selector(move || format!("slider-{name}"))
            .relative()
            .h(px(20.))
            .w_full()
            .when(enabled, |this| this.cursor_pointer())
            .child(listen)
            .child(
                div()
                    .absolute()
                    .top(px(7.))
                    .left_0()
                    .w_full()
                    .h(px(6.))
                    .rounded(px(3.))
                    .bg(t.border_hairline_strong),
            )
            .child(
                // the thumb's centre travels from one end of this box to the other
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(px(THUMB / 2.))
                    .right(px(THUMB / 2.))
                    .child(
                        div()
                            .absolute()
                            .top(px(7.))
                            .h(px(6.))
                            .left(relative(zero.min(at)))
                            .w(relative((at - zero).abs()))
                            .bg(t.primary),
                    )
                    .when(ring, |this| {
                        this.child(
                            div()
                                .debug_selector(move || format!("ring-{name}"))
                                .absolute()
                                .top(px(-2.))
                                .left(relative(at))
                                .ml(px(-12.))
                                .size(px(24.))
                                .rounded_full()
                                .border_2()
                                .border_color(t.ring_muted),
                        )
                    })
                    .child(
                        div()
                            .absolute()
                            .top(px(2.))
                            .left(relative(at))
                            .ml(px(-THUMB / 2.))
                            .size(px(THUMB))
                            .rounded_full()
                            .bg(t.background)
                            .border_2()
                            .border_color(t.primary),
                    ),
            )
            .when(enabled, |this| {
                this.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, e: &MouseDownEvent, window, cx| {
                        let row = &this.rows[index];
                        row.focus.focus(window, cx);
                        let track = row.track.get();
                        let (x, width) = (f32::from(e.position.x - track.left()), f32::from(track.size.width));
                        let value = this
                            .state
                            .read(cx)
                            .ed
                            .editor
                            .session
                            .as_ref()
                            .and_then(|s| adjust_ui::get(&s.adjust, name))
                            .unwrap_or(0);
                        // a press on the thumb grabs it (a double click there must not jump first), the bare track
                        // jumps
                        let thumb = THUMB / 2. + ratio(value, min, max) * (width - THUMB);
                        if e.click_count == 2 {
                            reset(&this.state, name, cx);
                        } else {
                            this.dragging = Some(index);
                            if (x - thumb).abs() > THUMB / 2. {
                                this.drag_to(index, e.position.x, cx);
                            }
                        }
                        cx.notify();
                    }),
                )
            });

        let state = self.state.clone();
        let number = div()
            .id(SharedString::from(format!("value-{name}")))
            .debug_selector(move || format!("value-{name}"))
            .w(px(32.))
            .flex_none()
            .flex()
            .justify_end()
            .text_size(px(13.))
            .font_weight(if value != 0 {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::MEDIUM
            })
            .text_color(if value != 0 { t.foreground } else { t.muted_foreground })
            .when(enabled, |this| {
                this.on_mouse_down(MouseButton::Left, move |e, _, cx| {
                    if e.click_count == 2 {
                        reset(&state, name, cx);
                    }
                })
            })
            .child(text);

        let state = self.state.clone();
        div()
            .id(name)
            .debug_selector(move || format!("adj-{name}"))
            .relative()
            .h(px(40.))
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(2.))
            .when(!enabled, |this| this.opacity(0.5))
            .when(enabled, |this| {
                this.on_key_down(move |e: &KeyDownEvent, _, cx| {
                    let k = &e.keystroke;
                    if k.modifiers.control || k.modifiers.alt || k.modifiers.platform {
                        return;
                    }
                    let now = state
                        .read(cx)
                        .ed
                        .editor
                        .session
                        .as_ref()
                        .and_then(|s| adjust_ui::get(&s.adjust, name))
                        .unwrap_or(0);
                    match key_value(&k.key, k.modifiers.shift, now, min, max) {
                        Some(Some(value)) => commit(&state, name, value, cx),
                        Some(None) => reset(&state, name, cx),
                        None => return,
                    }
                    cx.stop_propagation();
                })
            })
            .child(focus_target(
                SharedString::from(format!("focus-{name}")),
                enabled.then_some(&focus),
            ))
            .child(
                div()
                    .flex()
                    .h(px(18.))
                    .items_center()
                    .gap(px(6.))
                    .child(div().flex_1().min_w_0().truncate().text_size(px(12.)).child(label))
                    .child(number),
            )
            .child(slider)
            .into_any_element()
    }
}

impl Render for AdjustPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let s = self.state.read(cx);
        let exporting = s.ed.export.view.exporting;
        let adj =
            s.ed.editor
                .session
                .as_ref()
                .map(|s| s.adjust.clone())
                .unwrap_or_default();
        if exporting {
            self.dragging = None;
        }

        let reset_button = |target: &'static str, neutral: bool| {
            let state = self.state.clone();
            Button::new(SharedString::from(format!("reset-{target}")))
                .icon(gpui_component::Icon::empty().path(Icon::RotateCcw.path()))
                .disabled(neutral || exporting)
                .on_click(move |_, _, cx| reset(&state, target, cx))
        };
        let all = div().flex().child(
            div().debug_selector(|| "reset-all".into()).child(
                reset_button("all", adjust_ui::is_neutral(&adj))
                    .outline()
                    .small()
                    .label(tr("Reset all").into_owned()),
            ),
        );

        let mut card = card(cx)
            .debug_selector(|| "adjust-card".into())
            .child(
                div()
                    .truncate()
                    .text_size(px(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(tr("Adjustments").into_owned()),
            )
            .child(all);
        for (i, (section, title)) in [
            (Section::Light, "Light"), // tr
            (Section::Color, "Color"), // tr
            (Section::Detail, "Detail"), // tr
        ]
        .into_iter()
        .enumerate()
        {
            let id = section.id();
            let open = self.open[i];
            let reset = reset_button(id, adjust_ui::section_is_neutral(&adj, section))
                .ghost()
                .xsmall();
            let panel = cx.entity();
            let mut group =
                div()
                    .flex()
                    .flex_col()
                    .child(section_header(id, title, open, Some(reset), move |_, cx| {
                        panel.update(cx, |this, cx| {
                            this.open[i] = !this.open[i];
                            cx.notify();
                        })
                    }));
            if open {
                let rows: Vec<_> = self
                    .rows
                    .iter()
                    .filter(|r| ADJ_FIELDS[r.index].4 == section)
                    .map(|r| self.row(r, &adj, !exporting, window, cx))
                    .collect();
                group = group.child(div().flex().flex_col().gap(px(6.)).pt(px(4.)).children(rows));
            }
            card = card.child(group);
        }
        card
    }
}

#[cfg(all(test, feature = "gpui-test", target_os = "linux"))]
mod tests {
    // Items are named one by one: `use gpui::*` would shadow `#[test]`.
    use gpui::{point, px, Entity, Modifiers, MouseButton, MouseDownEvent, TestAppContext, VisualTestContext};
    use recorder::editor::adjust::Adjustments;
    use recorder::editor::adjust_ui::{self, ADJ_FIELDS};

    use super::slider_value;
    use crate::editor::tests::{at, editor, open};
    use crate::state::AppState;

    fn value(state: &Entity<AppState>, cx: &mut VisualTestContext, name: &str) -> i32 {
        state.read_with(cx, |s, _| adjust_ui::get(&adjustments(s), name).unwrap())
    }

    fn adjustments(s: &AppState) -> Adjustments {
        s.ed.editor.session.as_ref().unwrap().adjust.clone()
    }

    fn click(cx: &mut VisualTestContext, selector: &'static str) {
        let middle = at(cx, selector).center();
        cx.simulate_click(middle, Modifiers::none());
        cx.run_until_parked();
    }

    /// A press on `selector`, `x` from its left edge.
    fn press(cx: &mut VisualTestContext, selector: &'static str, x: f32, clicks: usize) {
        let b = at(cx, selector);
        let position = point(b.left() + px(x), b.center().y);
        cx.simulate_event(MouseDownEvent {
            button: MouseButton::Left,
            position,
            modifiers: Modifiers::none(),
            click_count: clicks,
            first_mouse: false,
        });
        cx.simulate_mouse_up(position, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
    }

    #[test]
    fn slider_value_maps_thumb_centres() {
        assert_eq!(
            (
                slider_value(8.0, 216.0, -100, 100),
                slider_value(108.0, 216.0, -100, 100),
                slider_value(999.0, 216.0, 0, 100)
            ),
            (-100, 0, 100)
        );
    }

    #[gpui::test]
    fn pointer_keys_and_resets(cx: &mut TestAppContext) {
        let (state, cx, _lang) = editor(cx, "adjust-input", 1100., 1600.);
        open(&state, cx, "/v/a.mp4");
        let width = f32::from(at(cx, "slider-exposure").size.width);
        // the thumb (in the middle) is only grabbed, the bare track jumps
        press(cx, "slider-exposure", width / 2. + 3., 1);
        assert_eq!(value(&state, cx, "exposure"), 0);
        press(cx, "slider-exposure", width - 8., 1);
        assert_eq!(value(&state, cx, "exposure"), 100);
        // the press left the focus on the slider
        for (keys, want) in [
            ("left", 99),
            ("shift-down", 89),
            ("home", -100),
            ("shift-right", -90),
            ("end", 100),
        ] {
            cx.simulate_keystrokes(keys);
            cx.run_until_parked();
            assert_eq!(value(&state, cx, "exposure"), want, "{keys}");
        }
        assert!(cx.debug_bounds("ring-exposure").is_some(), "no ring on keyboard focus");
        cx.simulate_keystrokes("0");
        cx.run_until_parked();
        assert_eq!(value(&state, cx, "exposure"), 0);
        // a drag follows the pointer past the end of the track, and stops at the release
        let b = at(cx, "slider-sharpness");
        let start = point(b.left() + px(8.), b.center().y);
        cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(
            point(b.right() + px(50.), start.y + px(90.)),
            MouseButton::Left,
            Modifiers::none(),
        );
        cx.run_until_parked();
        assert_eq!(value(&state, cx, "sharpness"), 100);
        cx.simulate_mouse_up(start, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(start, None, Modifiers::none());
        cx.run_until_parked();
        assert_eq!(value(&state, cx, "sharpness"), 100);
        // double click on the slider or the number
        press(cx, "slider-sharpness", width - 8., 2);
        assert_eq!(value(&state, cx, "sharpness"), 0);
        press(cx, "slider-tint", 8., 1);
        press(cx, "value-tint", 20., 2);
        assert_eq!(value(&state, cx, "tint"), 0);
    }

    #[gpui::test]
    fn section_and_all_reset_and_folding(cx: &mut TestAppContext) {
        let (state, cx, _lang) = editor(cx, "adjust-reset", 1100., 1600.);
        open(&state, cx, "/v/a.mp4");
        let set = |cx: &mut VisualTestContext| {
            for name in ["exposure", "tint", "vignette"] {
                let width = f32::from(at(cx, "slider-exposure").size.width);
                let selector = match name {
                    "exposure" => "slider-exposure",
                    "tint" => "slider-tint",
                    _ => "slider-vignette",
                };
                press(cx, selector, width - 8., 1);
            }
        };
        let changed = |cx: &mut VisualTestContext| {
            state.read_with(cx, |s, _| {
                let adj = adjustments(s);
                ADJ_FIELDS
                    .iter()
                    .filter(|f| adjust_ui::get(&adj, f.0) != Some(0))
                    .map(|f| f.0)
                    .collect::<Vec<_>>()
            })
        };
        set(cx);
        assert_eq!(changed(cx), ["exposure", "tint", "vignette"]);
        click(cx, "reset-all");
        assert!(changed(cx).is_empty());
        set(cx);
        // the section's reset button sits left of its chevron
        let chevron = at(cx, "fold-color");
        cx.simulate_click(point(chevron.left() - px(12.), chevron.center().y), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(changed(cx), ["exposure", "vignette"]);
        click(cx, "fold-light");
        assert!(cx.debug_bounds("adj-exposure").is_none());
        at(cx, "adj-tint");
        click(cx, "fold-light");
        at(cx, "adj-exposure");
    }

    #[gpui::test]
    fn sliders_are_dead_while_exporting(cx: &mut TestAppContext) {
        let (state, cx, _lang) = editor(cx, "adjust-locked", 1100., 1600.);
        open(&state, cx, "/v/a.mp4");
        press(cx, "slider-exposure", 8., 1);
        state.update(cx, |s, cx| {
            s.ed.export.view.exporting = true;
            cx.notify();
        });
        cx.run_until_parked();
        press(cx, "slider-exposure", 60., 1);
        press(cx, "slider-exposure", 60., 2);
        cx.simulate_keystrokes("right");
        click(cx, "reset-all");
        assert_eq!(value(&state, cx, "exposure"), -100);
    }

    #[gpui::test]
    fn tab_scrolls_the_focused_row_into_view(cx: &mut TestAppContext) {
        let (state, cx, _lang) = editor(cx, "adjust-tab", 720., 520.);
        open(&state, cx, "/v/a.mp4");
        let bar = at(cx, "editor-left").bottom(); // the side column is as tall
        assert!(at(cx, "adj-vignette").top() > bar, "the last row starts out of view");
        press(cx, "slider-exposure", 8., 1);
        for _ in 0..40 {
            cx.simulate_keystrokes("tab");
            cx.run_until_parked();
            if cx.debug_bounds("ring-vignette").is_some() {
                break;
            }
        }
        assert!(
            cx.debug_bounds("ring-vignette").is_some(),
            "Tab never reached the last slider"
        );
        let row = at(cx, "adj-vignette");
        assert!(row.bottom() <= bar + px(1.) && row.top() >= px(0.), "{row:?} {bar:?}");
    }

    #[gpui::test]
    fn nothing_is_wider_than_the_column(cx: &mut TestAppContext) {
        let (state, cx, _lang) = editor(cx, "adjust-narrow", 640., 480.);
        open(&state, cx, "/v/a.mp4");
        let card = at(cx, "adjust-card");
        for selector in [
            "adj-exposure",
            "value-exposure",
            "slider-exposure",
            "reset-all",
            "fold-light",
        ] {
            let b = at(cx, selector);
            assert!(
                b.left() >= card.left() && b.right() <= card.right(),
                "{selector} {b:?} {card:?}"
            );
        }
    }
}
