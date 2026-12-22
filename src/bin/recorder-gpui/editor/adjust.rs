//! The adjustments panel (`ui/pages/editor-adjust.slint`).

use gpui::{div, Context, Entity, IntoElement, Render, Window};

use crate::state::AppState;

/// The sliders.
pub struct AdjustPanel {
    #[allow(dead_code)] // read once the view is drawn
    state: Entity<AppState>,
}

impl AdjustPanel {
    pub fn new(state: Entity<AppState>, _: &mut Window, _: &mut Context<Self>) -> AdjustPanel {
        AdjustPanel { state }
    }
}

impl Render for AdjustPanel {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}
