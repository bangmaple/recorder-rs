//! Text to the Windows clipboard (CF_UNICODETEXT) with plain Win32 calls; no crate.

use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::CF_UNICODETEXT;

const OPEN_TRIES: usize = 5;
const OPEN_PAUSE: std::time::Duration = std::time::Duration::from_millis(10);

/// Runs `f` up to `tries` times (at least once), calling `pause` between failures; the last error is returned.
/// Another program holding the clipboard open makes `OpenClipboard` fail for a moment.
pub fn retry<T, E>(tries: usize, mut f: impl FnMut() -> Result<T, E>, mut pause: impl FnMut()) -> Result<T, E> {
    let mut left = tries.max(1);
    loop {
        match f() {
            Ok(v) => return Ok(v),
            Err(e) if left <= 1 => return Err(e),
            Err(_) => {
                left -= 1;
                pause();
            }
        }
    }
}

/// Puts `text` on the clipboard, owned by the window `owner` (a clipboard opened without an owner cannot be given
/// data after `EmptyClipboard`). Not run by any test (it would replace the user's clipboard).
pub fn set_text(owner: Option<HWND>, text: &str) -> Result<(), String> {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = wide.len() * 2;
    // SAFETY: `mem` is a fresh movable block of `bytes` bytes; it is written only while locked and, once
    // SetClipboardData succeeds, owned by the system (never freed here); on every earlier failure it is freed here.
    unsafe {
        let mem: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE, bytes).map_err(|e| format!("clipboard: {e}"))?;
        let dst = GlobalLock(mem);
        if dst.is_null() {
            let _ = GlobalFree(Some(mem));
            return Err("clipboard: could not lock memory".into());
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), dst as *mut u16, wide.len());
        let _ = GlobalUnlock(mem);
        if let Err(e) = retry(OPEN_TRIES, || OpenClipboard(owner), || std::thread::sleep(OPEN_PAUSE)) {
            let _ = GlobalFree(Some(mem));
            return Err(format!("clipboard is busy: {e}"));
        }
        let _ = EmptyClipboard();
        let set = SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(mem.0)));
        let _ = CloseClipboard();
        if let Err(e) = set {
            let _ = GlobalFree(Some(mem));
            return Err(format!("clipboard: {e}"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::retry;
    use std::cell::Cell;

    #[test]
    fn retry_stops_at_the_first_success_pauses_between_failures_and_gives_up_after_n() {
        let (calls, pauses) = (Cell::new(0), Cell::new(0));
        let ok: Result<u32, &str> = retry(5, || { calls.set(calls.get() + 1); if calls.get() == 3 { Ok(7) } else { Err("busy") } }, || pauses.set(pauses.get() + 1));
        assert_eq!((ok, calls.get(), pauses.get()), (Ok(7), 3, 2));
        let (calls, pauses) = (Cell::new(0), Cell::new(0));
        let err: Result<u32, &str> = retry(5, || { calls.set(calls.get() + 1); Err("busy") }, || pauses.set(pauses.get() + 1));
        assert_eq!((err, calls.get(), pauses.get()), (Err("busy"), 5, 4), "5 tries, no pause after the last");
        let calls = Cell::new(0);
        let _: Result<u32, &str> = retry(0, || { calls.set(calls.get() + 1); Err("x") }, || {});
        assert_eq!(calls.get(), 1, "at least one try");
    }
}
