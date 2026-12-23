//! The gear sheet. A stub: nothing opens it yet.

use gpui::{AnyElement, App, Entity, Window};

use crate::{state::AppState, theme::Tokens};

pub fn overlay(_state: &Entity<AppState>, _window: &mut Window, _cx: &mut App, _t: &Tokens) -> Option<AnyElement> {
    None
}
