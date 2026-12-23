//! Global shortcuts: the GlobalShortcuts portal on Wayland, the fixed F12 keys polled on Windows.

use gpui::{App, Entity};
use recorder::app::{
    hotkey::{dispatch, Do, HotAction},
    record::{pause_toggle, toggle, Ctx},
};

use crate::{
    host::{with_host, UiHost},
    state::AppState,
};

/// What a decoded shortcut does, from any source.
pub fn run(h: &UiHost, c: &Ctx, action: HotAction) {
    match dispatch(action) {
        Do::Toggle => toggle(h, c),
        Do::Take { region } => h.take_shot(region),
        Do::Pause => {
            let _ = pause_toggle(h, c);
        }
    }
}

#[allow(dead_code)] // the sources report through the channel; tests and the key poll call it directly
pub fn run_action(state: &Entity<AppState>, action: HotAction, cx: &mut App) {
    with_host(state, cx, |h, c| run(h, c, action));
}

/// Binds the shortcuts. Called from `main` only, so that no test opens a portal dialog.
pub fn wire(state: &Entity<AppState>, cx: &mut App) {
    #[cfg(target_os = "linux")]
    wire_portal(state, cx);
    #[cfg(windows)]
    wire_keys(state.clone(), cx);
    #[cfg(not(any(windows, target_os = "linux")))]
    let _ = (state, cx);
}

#[cfg(target_os = "linux")]
fn explain(text: String) -> String {
    // the portal refuses an app it cannot name, and a bare AppImage installs no desktop file
    if !text.contains("NotAllowed") {
        return text;
    }
    let file = format!("{}.desktop", recorder::platform::notify::APP_ID);
    recorder::i18n::trf("Global shortcuts are off. Put a {0} file in ~/.local/share/applications whose Exec line starts this app, then restart it.", &[&file])
}

#[cfg(target_os = "linux")]
fn wire_portal(state: &Entity<AppState>, cx: &mut App) {
    use crate::host::Msg;
    use recorder::app::hotkey::{pick_backend, spawn_portal};
    use recorder::platform::linux::shortcuts::{AshpdShortcuts, PortalShortcuts};

    let wayland = recorder::engine::video_input::wayland_session();
    let (text, jobs) = state.update(cx, |s, cx| {
        s.portal_available = wayland;
        cx.notify();
        (s.jobs.clone(), s.jobs.clone())
    });
    let spawned = spawn_portal(
        move || {
            pick_backend(wayland, || {
                Box::new(PortalShortcuts::new(Box::new(AshpdShortcuts::new())))
            })
        },
        move |t| text.send(Msg::ShortcutsText(explain(t))).is_ok(),
        move |a| jobs.send(Msg::Hot(a)).is_ok(),
    );
    if let Err(e) = spawned {
        eprintln!("recorder-gpui: cannot start the shortcut worker: {e}");
    }
}

/// Polled, not registered: RegisterHotKey fails when another process owns F12.
#[cfg(windows)]
fn wire_keys(state: Entity<AppState>, cx: &mut App) {
    use recorder::app::hotkey::KeyPoll;
    use recorder::platform::hotkey::{key_down, VK_CONTROL, VK_F12, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT};

    let weak = state.downgrade();
    cx.spawn(async move |cx| {
        let mut keys = KeyPoll::default();
        loop {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(30))
                .await;
            let Some(state) = weak.upgrade() else { break };
            let alt = key_down(VK_MENU) || key_down(VK_LWIN) || key_down(VK_RWIN);
            if let Some(a) = keys.poll(key_down(VK_F12), key_down(VK_SHIFT), key_down(VK_CONTROL), alt) {
                cx.update(|cx| run_action(&state, a, cx));
            }
        }
    })
    .detach();
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::explain;

    #[test]
    fn a_refused_bind_says_which_file_to_install() {
        let _lang = crate::tests::lang_lock();
        let told = explain("Portal request failed: org.freedesktop.portal.Error.NotAllowed: An app id is required".into());
        assert!(told.contains("rs.recorder.Gpui.desktop") && told.contains("~/.local/share/applications"), "{told}");
        let other = "Record: F12".to_string();
        assert_eq!(explain(other.clone()), other);
    }
}
