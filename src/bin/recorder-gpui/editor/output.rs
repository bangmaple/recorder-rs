//! The output and subtitle cards (`ui/pages/editor-output.slint`).

use gpui::{div, Context, Entity, IntoElement, Render, Window};

use crate::state::AppState;

/// Frame rate, size, codec and quality.
pub struct OutputPanel {
    #[allow(dead_code)] // read once the view is drawn
    state: Entity<AppState>,
}

impl OutputPanel {
    pub fn new(state: Entity<AppState>, _: &mut Window, _: &mut Context<Self>) -> OutputPanel {
        OutputPanel { state }
    }
}

impl Render for OutputPanel {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// Subtitle mode, language and model.
pub struct SubtitlesPanel {
    #[allow(dead_code)] // read once the view is drawn
    state: Entity<AppState>,
}

impl SubtitlesPanel {
    pub fn new(state: Entity<AppState>, _: &mut Window, _: &mut Context<Self>) -> SubtitlesPanel {
        SubtitlesPanel { state }
    }
}

impl Render for SubtitlesPanel {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}
