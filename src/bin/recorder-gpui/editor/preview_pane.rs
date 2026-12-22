//! The preview picture and the Compare button (`ui/components/preview-pane.slint`).

use gpui::{div, App, Context, Entity, IntoElement, Render, Window};

use crate::state::AppState;

/// The frame at the playhead.
pub struct PreviewPane {
    #[allow(dead_code)] // read once the view is drawn
    state: Entity<AppState>,
}

impl PreviewPane {
    pub fn new(state: Entity<AppState>, _: &mut Window, _: &mut Context<Self>) -> PreviewPane {
        PreviewPane { state }
    }
}

impl Render for PreviewPane {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// Held to see the frame without the adjustments; it sits in the time readout row.
pub fn compare_button(_state: &Entity<AppState>, _cx: &App) -> impl IntoElement {
    div()
}
