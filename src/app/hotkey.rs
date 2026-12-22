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

/// The key poll of the fixed hotkeys (Windows): one action per F12 press, however long it is held.
#[derive(Default)]
pub struct KeyPoll {
    was_down: bool,
}

impl KeyPoll {
    pub fn poll(&mut self, f12: bool, shift: bool, ctrl: bool, alt_or_win: bool) -> Option<HotAction> {
        let action = decode(f12 && !self.was_down, shift, ctrl, alt_or_win);
        self.was_down = f12;
        action
    }
}

/// Binds the shortcuts on a worker (the compositor's dialog may wait for the user), hands `on_text` what it bound (or why
/// nothing is) and every activation to `on_action`, until that returns false. Both run on the worker.
#[cfg(target_os = "linux")]
pub fn spawn_portal(
    backend: impl FnOnce() -> Box<dyn crate::platform::linux::shortcuts::ShortcutBackend> + Send + 'static,
    on_text: impl FnOnce(String) -> bool + Send + 'static,
    on_action: impl Fn(HotAction) -> bool + Send + 'static,
) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("shortcuts".into())
        .spawn(move || {
            let mut backend = backend();
            let text = match backend.bind() {
                Ok(bound) => crate::platform::linux::shortcuts::settings_text(&bound),
                Err(why) => why,
            };
            let _ = on_text(text);
            for a in backend.events() {
                if !on_action(from_portal(a)) {
                    break;
                }
            }
        })
        .map(drop)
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
        Box::new(Unavailable(crate::i18n::tr(SHORTCUTS_UNAVAILABLE).replace("recorder-rs", crate::platform::paths::app_name())))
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
    fn a_held_key_fires_once_per_press() {
        let mut k = KeyPoll::default();
        let got: Vec<_> = [false, true, true, false, true].into_iter().map(|f12| k.poll(f12, false, false, false)).collect();
        assert_eq!(got, [None, Some(HotAction::Record), None, None, Some(HotAction::Record)]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_unavailable_portal_reports_why_and_never_acts() {
        use crate::platform::linux::shortcuts::Unavailable;
        use std::sync::mpsc::channel;
        let (tx, rx) = channel();
        let (act_tx, act_rx) = channel();
        spawn_portal(
            || Box::new(Unavailable("why".into())),
            move |t| tx.send(t).is_ok(),
            move |a| act_tx.send(a).is_ok(),
        )
        .unwrap();
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(5)).as_deref(), Ok("why"));
        // the worker ends without acting: its sender is dropped
        assert!(act_rx.recv_timeout(std::time::Duration::from_secs(5)).is_err());
    }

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
