//! The clip cards (`ui/components/clip-strip.slint`).

use gpui::{div, Context, Entity, IntoElement, Render, Window};

use crate::state::AppState;

/// Select, add, remove and reorder clips.
pub struct ClipStrip {
    #[allow(dead_code)] // read once the view is drawn
    state: Entity<AppState>,
}

impl ClipStrip {
    pub fn new(state: Entity<AppState>, _: &mut Window, _: &mut Context<Self>) -> ClipStrip {
        ClipStrip { state }
    }
}

impl Render for ClipStrip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}
