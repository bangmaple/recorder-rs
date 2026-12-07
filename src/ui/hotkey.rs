//! Fixed hotkeys: F12 record, Shift+F12 pause, Ctrl+F12 screenshot, Ctrl+Shift+F12 region screenshot.

use recorder::platform::hotkey::{VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotAction {
    Record,
    Pause,
    Shot,
    RegionShot,
}

/// What an F12 key state means: plain starts/stops, Shift pauses/resumes, Ctrl a screenshot, Ctrl+Shift a region screenshot. Alt or Win
/// held (Ctrl+Alt+F12, Win+F12) belongs to something else: nothing special happens.
pub fn decode(f12_edge: bool, shift: bool, ctrl: bool, alt_or_win: bool) -> Option<HotAction> {
    if !f12_edge || alt_or_win {
        return None;
    }
    match (ctrl, shift) {
        (false, false) => Some(HotAction::Record),
        (true, false) => Some(HotAction::Shot),
        (true, true) => Some(HotAction::RegionShot),
        (false, true) => Some(HotAction::Pause),
    }
}

/// The portal's `HotAction` (a mirror in the lib, which cannot name this enum) as this module's, variant for variant.
#[cfg(target_os = "linux")]
pub fn from_portal(a: recorder::platform::linux::shortcuts::HotAction) -> HotAction {
    use recorder::platform::linux::shortcuts::HotAction as P;
    match a {
        P::Record => HotAction::Record,
        P::Pause => HotAction::Pause,
        P::Shot => HotAction::Shot,
        P::RegionShot => HotAction::RegionShot,
    }
}

/// The global shortcut backend: the GlobalShortcuts portal in a Wayland session (the compositor owns the keys there), nothing
/// elsewhere. Without it the window and `recorder-rs --toggle` still work; `bind` carries the user-facing reason.
#[cfg(target_os = "linux")]
pub fn pick_backend(wayland: bool, portal: impl FnOnce() -> Box<dyn recorder::platform::linux::shortcuts::ShortcutBackend>) -> Box<dyn recorder::platform::linux::shortcuts::ShortcutBackend> {
    use recorder::platform::linux::shortcuts::{Unavailable, SHORTCUTS_UNAVAILABLE};
    if wayland {
        portal()
    } else {
        Box::new(Unavailable(recorder::i18n::tr(SHORTCUTS_UNAVAILABLE).into_owned()))
    }
}

/// Binds the shortcuts on a worker (the compositor's dialog may wait for the user), shows what it bound (or why nothing is)
/// on the settings page, and delivers every activation to the UI thread.
#[cfg(target_os = "linux")]
pub fn wire_portal(ui: &crate::App, act: impl Fn(&crate::App, HotAction) + Send + Sync + 'static) {
    use recorder::platform::linux::shortcuts::{settings_text, AshpdShortcuts, PortalShortcuts};
    use slint::ComponentHandle;
    let weak = ui.as_weak();
    let act = std::sync::Arc::new(act);
    let spawned = std::thread::Builder::new().name("shortcuts".into()).spawn(move || {
        let mut backend = pick_backend(recorder::engine::video_input::wayland_session(), || Box::new(PortalShortcuts::new(Box::new(AshpdShortcuts::new()))));
        let text = match backend.bind() {
            Ok(bound) => settings_text(&bound),
            Err(why) => why,
        };
        let _ = weak.upgrade_in_event_loop(move |ui| ui.global::<crate::Portal>().set_shortcuts_text(text.into()));
        for a in backend.events() {
            let act = act.clone();
            if weak.upgrade_in_event_loop(move |ui| act(&ui, from_portal(a))).is_err() {
                break;
            }
        }
    });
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

/// What the key poll does for a decoded action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Do {
    Toggle,
    Take { region: bool },
    Pause,
}

pub fn dispatch(a: HotAction) -> Do {
    match a {
        HotAction::Record => Do::Toggle,
        HotAction::Shot => Do::Take { region: false },
        HotAction::RegionShot => Do::Take { region: true },
        HotAction::Pause => Do::Pause,
    }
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

    #[test]
    fn hotkey_decode_table() {
        assert_eq!(decode(false, false, false, false), None);
        assert_eq!(decode(false, true, true, false), None, "no edge");
        assert_eq!(decode(true, false, false, false), Some(HotAction::Record));
        assert_eq!(decode(true, false, true, false), Some(HotAction::Shot));
        assert_eq!(decode(true, true, true, false), Some(HotAction::RegionShot));
        assert_eq!(decode(true, true, false, false), Some(HotAction::Pause));
    }

    #[test]
    fn hotkey_shift_f12_pauses() {
        // every chord of Shift/Ctrl/Alt-or-Win on an F12 edge
        for (shift, ctrl, aw, want) in [
            (false, false, false, Some(Do::Toggle)),
            (true, false, false, Some(Do::Pause)),
            (false, true, false, Some(Do::Take { region: false })),
            (true, true, false, Some(Do::Take { region: true })),
            (false, false, true, None),
            (true, false, true, None),
            (false, true, true, None),
            (true, true, true, None),
        ] {
            assert_eq!(decode(true, shift, ctrl, aw).map(dispatch), want, "shift={shift} ctrl={ctrl} alt/win={aw}");
            assert_eq!(decode(false, shift, ctrl, aw), None, "no edge");
        }
    }

    #[test]
    fn alt_or_win_cancels_the_chord() {
        for (shift, ctrl) in [(false, false), (true, false), (false, true), (true, true)] {
            assert_eq!(decode(true, shift, ctrl, true), None, "Alt/Win with shift={shift} ctrl={ctrl}");
        }
        assert_eq!(decode(true, false, true, false), Some(HotAction::Shot));
    }

    #[test]
    fn decoded_shots_take_a_screenshot_and_never_toggle() {
        assert_eq!(dispatch(HotAction::Shot), Do::Take { region: false });
        assert_eq!(dispatch(HotAction::RegionShot), Do::Take { region: true });
        assert_eq!(dispatch(HotAction::Record), Do::Toggle);
        assert_eq!(dispatch(decode(true, false, true, false).unwrap()), Do::Take { region: false });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn portal_actions_map_variant_for_variant() {
        use recorder::platform::linux::shortcuts::HotAction as P;
        assert_eq!(from_portal(P::Record), HotAction::Record);
        assert_eq!(from_portal(P::Pause), HotAction::Pause);
        assert_eq!(from_portal(P::Shot), HotAction::Shot);
        assert_eq!(from_portal(P::RegionShot), HotAction::RegionShot);
        assert_eq!(dispatch(from_portal(P::RegionShot)), Do::Take { region: true });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn without_wayland_there_is_no_portal_and_the_reason_is_the_fallback_text() {
        use recorder::platform::linux::shortcuts::SHORTCUTS_UNAVAILABLE;
        let mut b = pick_backend(false, || panic!("the portal is not asked off Wayland"));
        assert_eq!(b.bind(), Err(recorder::i18n::tr(SHORTCUTS_UNAVAILABLE).into_owned()));
        assert!(b.events().try_recv().is_err(), "nothing ever fires");
    }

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
