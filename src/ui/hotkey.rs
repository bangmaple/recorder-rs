//! Fixed hotkeys decode (T11, T12).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotAction {
    Record,
    #[allow(dead_code)] // Shift+F12 arrives with pause (T12)
    Pause,
    Shot,
    RegionShot,
}

/// What an F12 key state means: plain starts/stops, Ctrl a screenshot, Ctrl+Shift a region screenshot. Alt or Win
/// held (Ctrl+Alt+F12, Win+F12) belongs to something else: nothing special happens.
pub fn decode(f12_edge: bool, shift: bool, ctrl: bool, alt_or_win: bool) -> Option<HotAction> {
    if !f12_edge || alt_or_win {
        return None;
    }
    match (ctrl, shift) {
        (false, false) => Some(HotAction::Record),
        (true, false) => Some(HotAction::Shot),
        (true, true) => Some(HotAction::RegionShot),
        (false, true) => None, // Pause, until T12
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
    Nothing,
}

pub fn dispatch(a: HotAction) -> Do {
    match a {
        HotAction::Record => Do::Toggle,
        HotAction::Shot => Do::Take { region: false },
        HotAction::RegionShot => Do::Take { region: true },
        HotAction::Pause => Do::Nothing,
    }
}

fn down(vk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY) -> bool {
    if let Some(f) = KEYS.with(|k| k.get()) {
        return f(vk.0);
    }
    (unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(vk.0 as i32) } as u16) & 0x8000 != 0
}

pub fn shift_down() -> bool {
    down(windows::Win32::UI::Input::KeyboardAndMouse::VK_SHIFT)
}

pub fn ctrl_down() -> bool {
    down(windows::Win32::UI::Input::KeyboardAndMouse::VK_CONTROL)
}

pub fn alt_or_win_down() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_LWIN, VK_MENU, VK_RWIN};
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
        assert_eq!(decode(true, true, false, false), None);
    }

    #[test]
    fn alt_or_win_cancels_the_chord() {
        for (shift, ctrl) in [(false, false), (false, true), (true, true)] {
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

    fn keys(vk: u16) -> bool {
        use windows::Win32::UI::Input::KeyboardAndMouse::*;
        vk == VK_SHIFT.0
    }

    #[test]
    fn key_state_seam_feeds_shift_and_chord() {
        KEYS.with(|k| k.set(Some(keys)));
        assert!(shift_down() && !ctrl_down() && !alt_or_win_down());
        KEYS.with(|k| k.set(None));
    }
}
