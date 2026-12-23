//! Text and images to the system clipboard. Windows: plain Win32 calls (CF_UNICODETEXT, CF_DIB), no crate; elsewhere
//! `arboard`. Never run by any test (they would replace the user's clipboard); only the pure helpers are tested.

use std::path::Path;

/// The window that owns the clipboard while it is written. Windows: its `HWND` (a clipboard opened without an owner
/// cannot be given data after `EmptyClipboard`); elsewhere the clipboard has no owner window and this is `()`.
#[cfg(windows)]
pub type Owner = windows::Win32::Foundation::HWND;
#[cfg(not(windows))]
pub type Owner = ();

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

/// CF_DIB payload: BITMAPINFOHEADER (40 bytes) + bottom-up 32-bit BGRA rows (`bgra` is top-down).
pub fn dib_bytes(w: u32, h: u32, bgra: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(40 + bgra.len());
    v.extend_from_slice(&40u32.to_le_bytes());
    v.extend_from_slice(&(w as i32).to_le_bytes());
    v.extend_from_slice(&(h as i32).to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&32u16.to_le_bytes());
    v.extend_from_slice(&[0u8; 24]); // BI_RGB, size/resolution/colours unused
    let row = w as usize * 4;
    for r in bgra.chunks(row.max(1)).rev() {
        v.extend_from_slice(r);
    }
    v
}

/// CF_HDROP payload for `set_file`: a DROPFILES header (`pFiles` = 20, no drop point, not non-client, wide chars) and the
/// UTF-16 path with its two NUL ends. Pure, so it is tested on every OS; only the Windows clipboard builds it.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn dropfiles(path: &Path) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(&20u32.to_le_bytes()); // pFiles
    v.extend_from_slice(&[0u8; 8]); // pt: the drop point, unused
    v.extend_from_slice(&[0u8; 4]); // fNC
    v.extend_from_slice(&1u32.to_le_bytes()); // fWide
    for u in path.to_string_lossy().encode_utf16().chain([0, 0]) {
        v.extend_from_slice(&u.to_le_bytes());
    }
    v
}

/// Image payload for `set_image_payload`, built on a worker thread. Windows: a CF_DIB (`dib_bytes`). Elsewhere: width and
/// height as little-endian `u32`, then the RGBA rows (`bgra` is swapped here).
pub fn image_payload(w: u32, h: u32, bgra: &[u8]) -> Vec<u8> {
    imp::image_payload(w, h, bgra)
}

/// Puts a payload from `image_payload` on the clipboard. Only the clipboard calls run on the calling (owner) thread.
pub fn set_image_payload(owner: Option<Owner>, payload: &[u8]) -> Result<(), String> {
    imp::set_image_payload(owner, payload)
}

/// Puts a top-down BGRA image on the clipboard (`image_payload` then `set_image_payload`).
pub fn set_image_bgra(owner: Option<Owner>, w: u32, h: u32, bgra: &[u8]) -> Result<(), String> {
    set_image_payload(owner, &image_payload(w, h, bgra))
}

/// Puts `text` on the clipboard.
pub fn set_text(owner: Option<Owner>, text: &str) -> Result<(), String> {
    imp::set_text(owner, text)
}

/// Puts the file at `path` on the clipboard, so a paste in Explorer, Finder or a file manager copies the file.
pub fn set_file(owner: Option<Owner>, path: &Path) -> Result<(), String> {
    imp::set_file(owner, path)
}

#[cfg(windows)]
mod imp {
    use super::{dib_bytes, dropfiles, retry, Owner};
    use std::path::Path;
    use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
    use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    use windows::Win32::System::Ole::{CF_DIB, CF_HDROP, CF_UNICODETEXT};

    const OPEN_TRIES: usize = 5;
    const OPEN_PAUSE: std::time::Duration = std::time::Duration::from_millis(10);

    pub fn image_payload(w: u32, h: u32, bgra: &[u8]) -> Vec<u8> {
        dib_bytes(w, h, bgra)
    }

    pub fn set_image_payload(owner: Option<Owner>, data: &[u8]) -> Result<(), String> {
        set_bytes(owner, CF_DIB.0 as u32, data)
    }

    pub fn set_file(owner: Option<Owner>, path: &Path) -> Result<(), String> {
        set_bytes(owner, CF_HDROP.0 as u32, &dropfiles(path))
    }

    /// Owned by the window `owner` (a clipboard opened without an owner cannot be given
    /// data after `EmptyClipboard`). 
    pub fn set_text(owner: Option<Owner>, text: &str) -> Result<(), String> {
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


    /// Puts `data` on the clipboard as `format` (a CF_* value). Not run by any test (it would replace the user's
    /// clipboard); only the clipboard calls run on the calling (owner) thread.
    fn set_bytes(owner: Option<Owner>, format: u32, data: &[u8]) -> Result<(), String> {
        // SAFETY: as in `set_text`: a fresh movable block, owned by the system once SetClipboardData succeeds.
        unsafe {
            let mem: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE, data.len()).map_err(|e| format!("clipboard: {e}"))?;
            let dst = GlobalLock(mem);
            if dst.is_null() {
                let _ = GlobalFree(Some(mem));
                return Err("clipboard: could not lock memory".into());
            }
            std::ptr::copy_nonoverlapping(data.as_ptr(), dst as *mut u8, data.len());
            let _ = GlobalUnlock(mem);
            if let Err(e) = retry(OPEN_TRIES, || OpenClipboard(owner), || std::thread::sleep(OPEN_PAUSE)) {
                let _ = GlobalFree(Some(mem));
                return Err(format!("clipboard is busy: {e}"));
            }
            let _ = EmptyClipboard();
            let set = SetClipboardData(format, Some(HANDLE(mem.0)));
            let _ = CloseClipboard();
            if let Err(e) = set {
                let _ = GlobalFree(Some(mem));
                return Err(format!("clipboard: {e}"));
            }
        }
        Ok(())
    }

}

#[cfg(not(windows))]
mod imp {
    use super::Owner;
    use std::path::Path;
    use std::sync::Mutex;

    pub fn image_payload(w: u32, h: u32, bgra: &[u8]) -> Vec<u8> {
        let mut v = Vec::with_capacity(8 + bgra.len());
        v.extend_from_slice(&w.to_le_bytes());
        v.extend_from_slice(&h.to_le_bytes());
        v.extend(bgra.as_chunks::<4>().0.iter().flat_map(|p| [p[2], p[1], p[0], p[3]]));
        v
    }

    /// Splits a payload from `image_payload`; `None` when the header or the pixel count does not fit.
    pub(super) fn split_payload(payload: &[u8]) -> Option<(usize, usize, &[u8])> {
        let (head, px) = (payload.get(..8)?, payload.get(8..)?);
        let w = u32::from_le_bytes(head[..4].try_into().ok()?) as usize;
        let h = u32::from_le_bytes(head[4..].try_into().ok()?) as usize;
        (w > 0 && h > 0 && w.checked_mul(h)?.checked_mul(4)? == px.len()).then_some((w, h, px))
    }

    /// Runs `f` on the handle in `slot`, opening it first if needed, and keeps it there: on X11 (XWayland under GNOME,
    /// which has no data-control protocol) and data-control the owner serves every paste, so dropping the last handle
    /// empties the clipboard although `set` returned `Ok`. A failed call drops it, so the next one reconnects.
    fn kept<T, E>(slot: &Mutex<Option<T>>, open: impl FnOnce() -> Result<T, E>, f: impl FnOnce(&mut T) -> Result<(), E>) -> Result<(), E> {
        let mut slot = slot.lock().unwrap_or_else(|p| p.into_inner());
        let mut handle = match slot.take() {
            Some(h) => h,
            None => open()?,
        };
        f(&mut handle)?;
        *slot = Some(handle);
        Ok(())
    }

    /// The process's one handle. A static is never dropped: what was copied is gone when the app quits.
    static CLIPBOARD: Mutex<Option<arboard::Clipboard>> = Mutex::new(None);

    fn with_clipboard(f: impl FnOnce(&mut arboard::Clipboard) -> Result<(), arboard::Error>) -> Result<(), String> {
        kept(&CLIPBOARD, arboard::Clipboard::new, f).map_err(|e| format!("clipboard: {e}"))
    }

    pub fn set_image_payload(_: Option<Owner>, payload: &[u8]) -> Result<(), String> {
        let (width, height, px) = split_payload(payload).ok_or("clipboard: malformed image")?;
        let img = arboard::ImageData { width, height, bytes: px.into() };
        with_clipboard(|c| c.set_image(img))
    }

    pub fn set_text(_: Option<Owner>, text: &str) -> Result<(), String> {
        with_clipboard(|c| c.set_text(text))
    }

    pub fn set_file(_: Option<Owner>, path: &Path) -> Result<(), String> {
        with_clipboard(|c| c.set().file_list(&[path]))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn payload_is_a_header_and_rgba_rows() {
            let p = image_payload(2, 1, &[1, 2, 3, 4, 5, 6, 7, 8]); // two BGRA pixels
            assert_eq!(&p[..8], &[2, 0, 0, 0, 1, 0, 0, 0]);
            assert_eq!(&p[8..], &[3, 2, 1, 4, 7, 6, 5, 8]);
            assert_eq!(split_payload(&p), Some((2, 1, &p[8..])));
        }

        #[test]
        fn the_handle_outlives_the_call_and_is_reused_until_a_call_fails() {
            struct Handle<'a>(&'a std::cell::Cell<u32>);
            impl Drop for Handle<'_> {
                fn drop(&mut self) {
                    self.0.set(self.0.get() + 1);
                }
            }
            let (made, dropped) = (std::cell::Cell::new(0), std::cell::Cell::new(0));
            let slot = Mutex::new(None);
            let open = || {
                made.set(made.get() + 1);
                Ok::<_, &str>(Handle(&dropped))
            };
            assert_eq!(kept(&slot, open, |_| Ok(())), Ok(()));
            assert_eq!(kept(&slot, open, |_| Ok(())), Ok(()));
            assert_eq!((made.get(), dropped.get()), (1, 0), "dropping the handle empties the clipboard");
            assert_eq!(kept(&slot, open, |_| Err("lost")), Err("lost"));
            assert_eq!(dropped.get(), 1, "a broken handle is reopened next time");
            assert_eq!(kept(&slot, || Err::<Handle, _>("no display"), |_| Ok(())), Err("no display"), "no handle, no success");
        }

        #[test]
        fn a_payload_that_does_not_fit_is_refused() {
            assert_eq!(split_payload(&[]), None);
            assert_eq!(split_payload(&[2, 0, 0, 0, 1, 0, 0, 0, 1, 2, 3]), None, "pixels short");
            assert_eq!(split_payload(&[0; 8]), None, "zero size");
            assert!(set_image_payload(None, &[1, 2, 3]).is_err());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{dib_bytes, dropfiles, retry};
    use std::path::Path;

    #[test]
    fn dropfiles_payload() {
        let p = dropfiles(Path::new(r"C:\a b\é.mp4"));
        assert_eq!(u32::from_le_bytes(p[0..4].try_into().unwrap()), 20, "pFiles: the paths start after the header");
        assert_eq!(&p[4..16], &[0u8; 12], "no drop point, not non-client");
        assert_eq!(u32::from_le_bytes(p[16..20].try_into().unwrap()), 1, "fWide: UTF-16 paths");
        let wide: Vec<u16> = p[20..].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        assert_eq!(wide, r"C:\a b\é.mp4".encode_utf16().chain([0, 0]).collect::<Vec<u16>>());
    }

    #[test]
    fn dib_bytes_layout() {
        let px: Vec<u8> = (0..16).collect(); // 2x2, rows [0..8) top, [8..16) bottom
        let d = dib_bytes(2, 2, &px);
        assert_eq!(d.len(), 40 + 16);
        assert_eq!(u32::from_le_bytes(d[0..4].try_into().unwrap()), 40);
        assert_eq!(i32::from_le_bytes(d[4..8].try_into().unwrap()), 2);
        assert_eq!(i32::from_le_bytes(d[8..12].try_into().unwrap()), 2);
        assert_eq!(u16::from_le_bytes(d[12..14].try_into().unwrap()), 1);
        assert_eq!(u16::from_le_bytes(d[14..16].try_into().unwrap()), 32);
        assert_eq!(&d[16..40], &[0u8; 24]);
        assert_eq!(&d[40..48], &px[8..16], "bottom row first");
        assert_eq!(&d[48..56], &px[0..8]);
    }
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
