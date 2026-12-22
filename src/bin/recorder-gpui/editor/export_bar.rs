//! The export bar at the bottom of `ui/pages/editor.slint`.

use gpui::{div, Context, Entity, IntoElement, Render, Window};

use crate::state::AppState;

/// Progress, result, Cancel and Export.
pub struct ExportBar {
    #[allow(dead_code)] // read once the view is drawn
    state: Entity<AppState>,
}

impl ExportBar {
    pub fn new(state: Entity<AppState>, _: &mut Window, _: &mut Context<Self>) -> ExportBar {
        ExportBar { state }
    }
}

impl Render for ExportBar {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}
