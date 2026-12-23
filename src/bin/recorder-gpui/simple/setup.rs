//! First-run setup. A stub: a first run goes straight to the panel.

use gpui::{AnyElement, App, Entity, Window};

use crate::{state::AppState, theme::Tokens};

pub fn view(_state: &Entity<AppState>, _window: &mut Window, _cx: &mut App, _t: &Tokens) -> Option<AnyElement> {
    None
}
