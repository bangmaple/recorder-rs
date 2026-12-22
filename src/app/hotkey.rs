//! Fixed hotkeys: F12 record, Shift+F12 pause, Ctrl+F12 screenshot, Ctrl+Shift+F12 region screenshot.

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

/// The portal's `HotAction` (its own copy in `platform::linux::shortcuts`, which does not name this enum) as this module's, variant for variant.
#[cfg(target_os = "linux")]
pub fn from_portal(a: crate::platform::linux::shortcuts::HotAction) -> HotAction {
    use crate::platform::linux::shortcuts::HotAction as P;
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
pub fn pick_backend(wayland: bool, portal: impl FnOnce() -> Box<dyn crate::platform::linux::shortcuts::ShortcutBackend>) -> Box<dyn crate::platform::linux::shortcuts::ShortcutBackend> {
    use crate::platform::linux::shortcuts::{Unavailable, SHORTCUTS_UNAVAILABLE};
    if wayland {
        portal()
    } else {
        Box::new(Unavailable(crate::i18n::tr(SHORTCUTS_UNAVAILABLE).into_owned()))
    }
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
        use crate::platform::linux::shortcuts::HotAction as P;
        assert_eq!(from_portal(P::Record), HotAction::Record);
        assert_eq!(from_portal(P::Pause), HotAction::Pause);
        assert_eq!(from_portal(P::Shot), HotAction::Shot);
        assert_eq!(from_portal(P::RegionShot), HotAction::RegionShot);
        assert_eq!(dispatch(from_portal(P::RegionShot)), Do::Take { region: true });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn without_wayland_there_is_no_portal_and_the_reason_is_the_fallback_text() {
        use crate::platform::linux::shortcuts::SHORTCUTS_UNAVAILABLE;
        let mut b = pick_backend(false, || panic!("the portal is not asked off Wayland"));
        assert_eq!(b.bind(), Err(crate::i18n::tr(SHORTCUTS_UNAVAILABLE).into_owned()));
        assert!(b.events().try_recv().is_err(), "nothing ever fires");
    }
}
