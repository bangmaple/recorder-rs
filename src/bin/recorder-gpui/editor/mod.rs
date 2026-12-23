//! The editor page (`ui/pages/editor.slint`): preview, readout, timeline, cut buttons and clips on the left, the
//! panels in a scrolling column on the right, the export bar at the bottom. One file per component.

mod adjust;
mod clip_strip;
mod export_bar;
pub mod model;
mod output;
mod preview_pane;
#[cfg(all(test, feature = "gpui-test", target_os = "linux"))]
pub(crate) mod tests;
mod timeline;

use recorder::i18n::{tr};
use gpui::{
    canvas, div, px, svg, AppContext, Context, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement,
    Pixels, Render, SharedString, Styled, Subscription, Window,
};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    dialog::DialogFooter,
    scroll::ScrollableElement,
    Disableable, Sizable, WindowExt,
};
use recorder::app::editor::Edit;

use crate::{assets::Icon, state::AppState, theme};

pub struct EditorPage {
    state: Entity<AppState>,
    preview: Entity<preview_pane::PreviewPane>,
    timeline: Entity<timeline::TimelineView>,
    clips: Entity<clip_strip::ClipStrip>,
    adjust: Entity<adjust::AdjustPanel>,
    output: Entity<output::OutputPanel>,
    subtitles: Entity<output::SubtitlesPanel>,
    export: Entity<export_bar::ExportBar>,
    /// Measured while drawing: the side column and the button labels follow it.
    page_w: Pixels,
    /// The replace question is on screen.
    asking: bool,
    _observe: Subscription,
}

impl EditorPage {
    pub fn new(state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> EditorPage {
        let observe = cx.observe_in(&state, window, |this: &mut EditorPage, _, window, cx| {
            this.ask(window, cx);
            cx.notify();
        });
        // a window reopened while the question is open asks again, once its root exists
        cx.defer_in(window, |this, window, cx| this.ask(window, cx));
        EditorPage {
            preview: cx.new(|cx| preview_pane::PreviewPane::new(state.clone(), window, cx)),
            timeline: cx.new(|cx| timeline::TimelineView::new(state.clone(), window, cx)),
            clips: cx.new(|cx| clip_strip::ClipStrip::new(state.clone(), window, cx)),
            adjust: cx.new(|cx| adjust::AdjustPanel::new(state.clone(), window, cx)),
            output: cx.new(|cx| output::OutputPanel::new(state.clone(), window, cx)),
            subtitles: cx.new(|cx| output::SubtitlesPanel::new(state.clone(), window, cx)),
            export: cx.new(|cx| export_bar::ExportBar::new(state.clone(), window, cx)),
            state,
            page_w: px(0.),
            asking: false,
            _observe: observe,
        }
    }

    /// tr("Replace the current edit?").into_owned() opens once per question, whatever page is shown.
    fn ask(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let open = self.state.read(cx).ed.replace_open;
        if open && !self.asking {
            let state = self.state.clone();
            window.open_alert_dialog(cx, move |dialog, _, _| {
                let (replace, keep) = (state.clone(), state.clone());
                let (confirm, button) = (state.clone(), state.clone());
                dialog
                    .title("Replace the current edit?")
                    .description(
                        div()
                            .debug_selector(|| "replace-question".into())
                            .child(tr("Your cuts and changes will be lost.").into_owned()),
                    )
                    // Enter that no button takes reaches the dialog as "ok": that keeps the edit too
                    .on_ok(move |_, _, cx| {
                        confirm.update(cx, |s, cx| s.cancel_replace(cx));
                        true
                    })
                    .on_cancel(move |_, _, cx| {
                        keep.update(cx, |s, cx| s.cancel_replace(cx));
                        true
                    })
                    // the first button takes the focus
                    .footer(
                        DialogFooter::new()
                            .child(Button::new("cancel").outline().label(tr("Keep editing").into_owned()).on_click(
                                move |_, window, cx| {
                                    button.update(cx, |s, cx| s.cancel_replace(cx));
                                    window.close_dialog(cx);
                                },
                            ))
                            .child(div().debug_selector(|| "replace-ok".into()).child(
                                Button::new("ok").danger().label(tr("Replace").into_owned()).on_click(move |_, window, cx| {
                                    replace.update(cx, |s, cx| s.confirm_replace(cx));
                                    window.close_dialog(cx);
                                }),
                            )),
                    )
            });
        }
        if !open && self.asking && window.has_active_dialog(cx) {
            // answered elsewhere (an agent's allowed open)
            window.close_dialog(cx);
        }
        self.asking = open;
    }

    fn add_button(&self, id: &'static str) -> Button {
        let state = self.state.clone();
        Button::new(id)
            .primary()
            .icon(gpui_component::Icon::empty().path(Icon::Plus.path()))
            .label(tr("Add files").into_owned())
            .on_click(move |_, window, cx| state.update(cx, |s, cx| s.add_clips(Some(window), cx)))
    }

    /// One of the cut buttons; a compact page drops the icons.
    fn cut_button(
        &self,
        label: &'static str,
        icon: Option<Icon>,
        enabled: bool,
        edit: impl Fn(&AppState) -> Option<Edit> + 'static,
    ) -> impl IntoElement {
        let state = self.state.clone();
        let button = Button::new(label)
            .outline()
            .small()
            .label(label)
            .disabled(!enabled)
            .on_click(move |_, _, cx| {
                state.update(cx, |s, cx| {
                    if let Some(edit) = edit(s) {
                        s.edit_session(edit, cx);
                    }
                })
            });
        div().debug_selector(move || format!("btn-{label}")).child(match icon {
            Some(icon) => button.icon(gpui_component::Icon::empty().path(icon.path())),
            None => button,
        })
    }
}

impl Render for EditorPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme::current(cx);
        let s = self.state.read(cx);
        let Some(view) = s.ed.editor.view() else {
            return div()
                .debug_selector(|| "editor-empty".into())
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(12.))
                .child(
                    svg()
                        .path(Icon::Scissors.path())
                        .size(px(32.))
                        .text_color(t.muted_foreground),
                )
                .child(
                    div()
                        .text_size(px(14.))
                        .text_color(t.muted_foreground)
                        .child(tr("Open a recording from Videos, or add files").into_owned()),
                )
                .child(
                    div()
                        .debug_selector(|| "editor-empty-add".into())
                        .child(self.add_button("empty-add")),
                )
                .into_any_element();
        };
        let exporting = s.ed.export.view.exporting;
        let right_w = (self.page_w * 0.3).max(px(150.)).min(px(220.));
        let compact = self.page_w - right_w - px(12.) < px(340.);
        let can_remove = view.playhead_seg.is_some() && view.segments.len() > 1;
        let is_cut = !matches!(view.segments[..], [(from, to)] if from <= 0.0005 && to >= 0.9995);
        let readout = SharedString::from(format!("{} / {}", view.playhead_text, view.duration_text));
        let compare = preview_pane::compare_button(&self.state, cx);
        let icon = |i: Icon| (!compact).then_some(i);

        let left = div()
            .debug_selector(|| "editor-left".into())
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(div().flex_1().min_h(px(48.)).child(self.preview.clone()))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(13.))
                            .font_weight(FontWeight::MEDIUM)
                            .child(readout),
                    )
                    .child(compare),
            )
            .child(div().flex_none().child(self.timeline.clone()))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .gap(px(6.))
                    .child(self.cut_button("Split", icon(Icon::Split), !exporting, |_| Some(Edit::Split))) // tr
                    .child(self.cut_button(
                        if compact { "Remove" } else { "Remove part" }, // tr
                        icon(Icon::Scissors),
                        can_remove && !exporting,
                        |s| {
                            let part = s.ed.editor.view()?.playhead_seg?;
                            Some(Edit::RemoveSegment(i32::try_from(part).ok()?))
                        },
                    ))
                    .child(self.cut_button(
                        if compact { "Undo" } else { "Undo cuts" }, // tr
                        icon(Icon::RotateCcw),
                        is_cut && !exporting,
                        |_| Some(Edit::UndoCuts),
                    )),
            )
            .child(div().flex_none().child(self.clips.clone()));

        let right = div().w(right_w).h_full().flex_none().child(
            div().size_full().overflow_y_scrollbar().id("editor-side").child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(self.adjust.clone())
                    .child(self.output.clone())
                    .child(self.subtitles.clone()),
            ),
        );

        let page = cx.entity();
        let measure = canvas(
            move |bounds, window, cx| {
                let width = bounds.size.width;
                if page.read(cx).page_w != width {
                    // a notify while drawing would be lost
                    window.defer(cx, move |_, cx| {
                        page.update(cx, |this, cx| {
                            this.page_w = width;
                            cx.notify();
                        })
                    });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full();

        div()
            .debug_selector(|| "editor-body".into())
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(measure)
            .child(div().flex().flex_1().min_h_0().gap(px(12.)).child(left).child(right))
            .child(div().flex_none().child(self.export.clone()))
            .into_any_element()
    }
}
