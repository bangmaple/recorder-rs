//! The timeline (`ui/components/timeline.slint`).

use gpui::{div, Context, Entity, IntoElement, Render, Window};

use crate::state::AppState;

/// Playhead, kept parts and trim handles.
pub struct TimelineView {
    #[allow(dead_code)] // read once the view is drawn
    state: Entity<AppState>,
}

impl TimelineView {
    pub fn new(state: Entity<AppState>, _: &mut Window, _: &mut Context<Self>) -> TimelineView {
        TimelineView { state }
    }
}

impl Render for TimelineView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}
