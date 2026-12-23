//! Widgets shared by the settings pages.
#![allow(dead_code)] // the pages that use them are not built yet

use std::cell::RefCell;

use gpui::{
    div, prelude::FluentBuilder as _, px, App, AppContext, Div, ElementId, Entity, FontWeight, InteractiveElement,
    IntoElement, ParentElement, SharedString, Stateful, StatefulInteractiveElement, Styled, Window,
};
use gpui_component::{
    searchable_list::{SearchableListItem, SearchableVec},
    select::{Select, SelectState},
    switch::Switch,
    tooltip::Tooltip,
    Disableable, IndexPath,
};

/// `ui/pages/page-title.slint`.
pub fn page_title(text: impl Into<SharedString>) -> impl IntoElement {
    div()
        .text_size(px(20.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(text.into())
}

/// `ui/components/setting-row.slint`: a fixed-width label, the control filling the rest.
pub fn setting_row(label: impl Into<SharedString>, content: impl IntoElement) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(16.))
        .min_h(px(36.))
        .child(
            div()
                .w(px(120.))
                .flex_none()
                .text_size(px(14.))
                .font_weight(FontWeight::MEDIUM)
                .child(label.into()),
        )
        .child(div().flex_1().min_w_0().flex().child(content))
}

/// `child` with a tooltip when there is a hint. The box around `child` has the debug selector `id`.
pub fn hinted(id: &'static str, hint: Option<SharedString>, child: impl IntoElement) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .min_w_0()
        .max_w_full()
        .debug_selector(move || format!("{id}-box"))
        // a long switch label wraps instead of running out of the window
        .child(div().min_w_0().debug_selector(move || id.into()).child(child))
        .when_some(hint, |this, hint| {
            this.tooltip(move |window, cx| {
                let hint = hint.clone();
                Tooltip::element(move |_, _| div().debug_selector(|| "hint".into()).child(hint.clone()))
                    .build(window, cx)
            })
        })
}

/// One dropdown row; its value is its position.
#[derive(Clone)]
pub struct Opt {
    pub index: usize,
    pub label: SharedString,
}

impl SearchableListItem for Opt {
    type Value = usize;

    fn title(&self) -> SharedString {
        self.label.clone()
    }

    fn value(&self) -> &usize {
        &self.index
    }

    fn render(&self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let index = self.index;
        div()
            .debug_selector(move || format!("row-{index}"))
            .child(self.label.clone())
    }
}

fn options(labels: &[SharedString]) -> SearchableVec<Opt> {
    let rows: Vec<Opt> = labels
        .iter()
        .enumerate()
        .map(|(index, label)| Opt {
            index,
            label: label.clone(),
        })
        .collect();
    SearchableVec::new(rows)
}

/// The row of `index`; none for -1 or a position past the end.
fn row(index: i32, len: usize) -> Option<IndexPath> {
    usize::try_from(index).ok().filter(|i| *i < len).map(IndexPath::new)
}

/// A dropdown over a list of labels. The owner subscribes to `SelectEvent::Confirm` of `state`.
pub struct Choice {
    pub state: Entity<SelectState<SearchableVec<Opt>>>,
    labels: RefCell<Vec<SharedString>>,
}

impl Choice {
    pub fn new(labels: Vec<SharedString>, index: i32, window: &mut Window, cx: &mut App) -> Choice {
        let items = options(&labels);
        let selected = row(index, labels.len());
        let state = cx.new(|cx| SelectState::new(items, selected, window, cx));
        Choice {
            state,
            labels: RefCell::new(labels),
        }
    }

    /// Shows the app's current list and pick; emits nothing, and touches nothing that already matches.
    pub fn sync(&self, labels: Vec<SharedString>, index: i32, window: &mut Window, cx: &mut App) {
        let relabel = *self.labels.borrow() != labels;
        let selected = row(index, labels.len());
        self.state.update(cx, |state, cx| {
            if relabel {
                state.set_items(options(&labels), window, cx);
            }
            if relabel || state.selected_value().copied() != selected.map(|ix| ix.row) {
                state.set_selected_index(selected, window, cx);
                cx.notify();
            }
        });
        if relabel {
            *self.labels.borrow_mut() = labels;
        }
    }

    pub fn render(&self, disabled: bool) -> Select<SearchableVec<Opt>> {
        Select::new(&self.state).disabled(disabled).w(px(220.)).h(px(36.))
    }
}

/// `ui/components/switch.slint`.
pub fn toggle(
    id: impl Into<ElementId>,
    on: bool,
    disabled: bool,
    on_change: impl Fn(&bool, &mut Window, &mut App) + 'static,
) -> Switch {
    Switch::new(id).checked(on).disabled(disabled).on_change(on_change)
}
