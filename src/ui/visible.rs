//! What the user can see decides which timers run: nothing ticks for a page that is not shown or a window that is
//! minimised. `on_change` is the one place that starts and stops the Videos rescan and the Games run poll.
use crate::App;
use slint::ComponentHandle;
use std::cell::Cell;

thread_local! {
    static MINIMIZED: Cell<bool> = const { Cell::new(false) };
}

/// Home (page 0) with its Videos / Images / Audios tab (1-3) in a window that is not minimised.
pub fn videos_visible(page: i32, home_tab: i32, minimized: bool) -> bool {
    page == 0 && (1..=3).contains(&home_tab) && !minimized
}

pub fn is_minimized() -> bool {
    MINIMIZED.with(Cell::get)
}

pub fn set_minimized(ui: &App, m: bool) {
    if MINIMIZED.with(|c| c.replace(m)) != m {
        on_change(ui);
    }
}

/// Re-evaluates every visibility-gated timer after the page, the Home tab or the minimised state changed.
pub fn on_change(ui: &App) {
    if (1..=3).contains(&ui.get_home_tab()) {
        super::videos::set_kind(ui, match ui.get_home_tab() {
            2 => recorder::videos::MediaKind::Image,
            3 => recorder::videos::MediaKind::Audio,
            _ => recorder::videos::MediaKind::Video,
        });
    }
    super::videos::set_running(ui, videos_visible(ui.get_page(), ui.get_home_tab(), is_minimized()));
    super::games::reevaluate(ui);
}

/// Hooks the page / tab notification and the window's minimise events.
pub fn wire(ui: &App) {
    let w = ui.as_weak();
    ui.on_page_shown(move |_, _| {
        if let Some(ui) = w.upgrade() {
            on_change(&ui);
        }
    });
    // winit reports a minimised window as a resize to 0x0 (and, where the platform says so, as occluded)
    use slint::winit_030::{winit::event::WindowEvent, EventResult, WinitWindowAccessor};
    let w = ui.as_weak();
    ui.window().on_winit_window_event(move |_, ev| {
        let m = match ev {
            WindowEvent::Resized(s) => Some(s.width == 0 || s.height == 0),
            WindowEvent::Occluded(o) => Some(*o),
            _ => None,
        };
        if let (Some(m), Some(ui)) = (m, w.upgrade()) {
            set_minimized(&ui, m);
        }
        EventResult::Propagate
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn videos_visible_table() {
        assert!(videos_visible(0, 1, false));
        assert!(!videos_visible(0, 0, false));
        assert!(!videos_visible(8, 1, false));
        assert!(!videos_visible(0, 1, true));
        assert!(videos_visible(0, 2, false) && videos_visible(0, 3, false));
    }
}
