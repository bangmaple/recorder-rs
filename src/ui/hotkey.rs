//! Fixed hotkeys decode (T11, T12).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotAction {
    Record,
    #[allow(dead_code)] // Shift+F12 arrives with pause (T12)
    Pause,
    Shot,
    RegionShot,
}

/// What an F12 key state means: plain starts/stops, Ctrl a screenshot, Ctrl+Shift a region screenshot.
pub fn decode(f12_edge: bool, shift: bool, ctrl: bool) -> Option<HotAction> {
    if !f12_edge {
        return None;
    }
    match (ctrl, shift) {
        (false, false) => Some(HotAction::Record),
        (true, false) => Some(HotAction::Shot),
        (true, true) => Some(HotAction::RegionShot),
        (false, true) => None, // Pause, until T12
    }
}

fn down(vk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY) -> bool {
    (unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(vk.0 as i32) } as u16) & 0x8000 != 0
}

pub fn shift_down() -> bool {
    down(windows::Win32::UI::Input::KeyboardAndMouse::VK_SHIFT)
}

pub fn ctrl_down() -> bool {
    down(windows::Win32::UI::Input::KeyboardAndMouse::VK_CONTROL)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkey_decode_table() {
        assert_eq!(decode(false, false, false), None);
        assert_eq!(decode(false, true, true), None, "no edge");
        assert_eq!(decode(true, false, false), Some(HotAction::Record));
        assert_eq!(decode(true, false, true), Some(HotAction::Shot));
        assert_eq!(decode(true, true, true), Some(HotAction::RegionShot));
        assert_eq!(decode(true, true, false), None);
    }
}
