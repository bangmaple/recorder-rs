//! The toolkit side of the fixed hotkeys (`recorder::app::hotkey` has the rules): the portal wiring and the key state.

use recorder::platform::hotkey::{VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT};

pub use recorder::app::hotkey::{dispatch, Do, HotAction};
#[cfg(target_os = "linux")]
pub use recorder::app::hotkey::from_portal;
#[cfg(target_os = "linux")]
use recorder::app::hotkey::{pick_backend, spawn_portal};

/// Binds the shortcuts on a worker (see `spawn_portal`), shows what it bound (or why nothing is)
/// on the settings page, and delivers every activation to the UI thread.
#[cfg(target_os = "linux")]
pub fn wire_portal(ui: &crate::App, act: impl Fn(&crate::App, HotAction) + Send + Sync + 'static) {
    use recorder::platform::linux::shortcuts::{AshpdShortcuts, PortalShortcuts};
    use slint::ComponentHandle;
    let (text_weak, weak) = (ui.as_weak(), ui.as_weak());
    let act = std::sync::Arc::new(act);
    let spawned = spawn_portal(
        || pick_backend(recorder::engine::video_input::wayland_session(), || Box::new(PortalShortcuts::new(Box::new(AshpdShortcuts::new())))),
        move |text| text_weak.upgrade_in_event_loop(move |ui| ui.global::<crate::Portal>().set_shortcuts_text(text.into())).is_ok(),
        move |a| {
            let act = act.clone();
            weak.upgrade_in_event_loop(move |ui| act(&ui, a)).is_ok()
        },
    );
    if let Err(e) = spawned {
        eprintln!("recorder-rs: cannot start the shortcut worker: {e}");
    }
}

thread_local! {
    /// Tests swap the key source (virtual-key code -> down).
    static KEYS: std::cell::Cell<Option<fn(u16) -> bool>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub fn use_keys(f: Option<fn(u16) -> bool>) {
    KEYS.with(|k| k.set(f));
}

fn down(vk: u16) -> bool {
    if let Some(f) = KEYS.with(|k| k.get()) {
        return f(vk);
    }
    recorder::platform::hotkey::key_down(vk)
}

pub fn shift_down() -> bool {
    down(VK_SHIFT)
}

pub fn ctrl_down() -> bool {
    down(VK_CONTROL)
}

pub fn alt_or_win_down() -> bool {
    down(VK_MENU) || down(VK_LWIN) || down(VK_RWIN)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(vk: u16) -> bool {
        vk == VK_SHIFT
    }

    #[test]
    fn key_state_seam_feeds_shift_and_chord() {
        KEYS.with(|k| k.set(Some(keys)));
        assert!(shift_down() && !ctrl_down() && !alt_or_win_down());
        KEYS.with(|k| k.set(None));
    }
}
