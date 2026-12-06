//! Polled key state for the fixed F12 hotkeys (`ui::hotkey` decodes the chords). A global shortcut is not registered
//! on any OS: `RegisterHotKey` fails when another program owns F12, so Windows polls; elsewhere nothing is polled yet.

/// Windows virtual-key codes, the one key vocabulary of the poll (also the test seam in `ui::hotkey`).
pub const VK_SHIFT: u16 = 0x10;
pub const VK_CONTROL: u16 = 0x11;
pub const VK_MENU: u16 = 0x12;
pub const VK_LWIN: u16 = 0x5B;
pub const VK_RWIN: u16 = 0x5C;
pub const VK_F12: u16 = 0x7B;

/// True while the key with virtual-key code `vk` is held down; always false off Windows.
pub fn key_down(vk: u16) -> bool {
    imp::key_down(vk)
}

#[cfg(windows)]
mod imp {
    pub fn key_down(vk: u16) -> bool {
        (unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(vk as i32) } as u16) & 0x8000 != 0
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn key_down(_vk: u16) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_codes_are_the_windows_virtual_keys() {
        assert_eq!([VK_SHIFT, VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN, VK_F12], [0x10, 0x11, 0x12, 0x5B, 0x5C, 0x7B]);
        #[cfg(windows)]
        {
            use windows::Win32::UI::Input::KeyboardAndMouse as k;
            assert_eq!([VK_SHIFT, VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN, VK_F12], [k::VK_SHIFT.0, k::VK_CONTROL.0, k::VK_MENU.0, k::VK_LWIN.0, k::VK_RWIN.0, k::VK_F12.0]);
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn nothing_is_polled_off_windows() {
        assert!(![VK_SHIFT, VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN, VK_F12].into_iter().any(key_down));
    }
}
