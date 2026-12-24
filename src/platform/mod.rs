//! Narrow per-OS facades. Leaf module: nothing here refers back to `ui`, `engine` or `control` (one exception: `primary_size`).
//! Rule: a facade function has the same signature on every OS; the Windows backend is the old code moved verbatim,
//! the other OSes get a real implementation or an honest "unsupported" answer (see `caps`).
pub mod caps;
pub mod clipboard;
// the Windows single exe's ffmpeg (its payload only with feature `embed-ffmpeg`); the private-folder checks also
// guard the downloaded builds
pub mod embed;
pub mod ffmpeg_builds;
pub mod hotkey;
#[cfg(target_os = "linux")]
pub mod linux;
pub mod locale;
pub mod notify;
pub mod macos;
pub mod net;
pub mod open;
pub mod paths;
pub mod process;
pub mod single_instance;
pub mod thread;
pub mod tools;
pub mod volume;
#[cfg(windows)]
pub mod win_overlay;

/// The size of the first PipeWire stream the app received (Wayland), with the display modes of that moment.
#[cfg(not(any(windows, target_os = "macos")))]
pub fn note_stream_size(size: (u32, u32)) {
    let modes = display_modes();
    let mut g = STREAM_SIZE.lock().unwrap_or_else(|e| e.into_inner());
    if g.is_none() && size.0 > 0 && size.1 > 0 {
        *g = Some((size, modes));
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
static STREAM_SIZE: std::sync::Mutex<Option<Seen>> = std::sync::Mutex::new(None);

/// A stream's size and the display modes when it arrived.
#[cfg(not(any(windows, target_os = "macos")))]
type Seen = ((u32, u32), Vec<(u32, u32)>);

/// The current mode of each display; empty when the compositor cannot be asked.
#[cfg(not(any(windows, target_os = "macos")))]
fn display_modes() -> Vec<(u32, u32)> {
    #[cfg(target_os = "linux")]
    return linux::outputs::modes();
    #[cfg(not(target_os = "linux"))]
    Vec::new()
}

/// The streamed size holds while the displays are as they were; after a change, the new mode of the display that had it
/// (else the first). Without a stream the first display, without that 1920x1080.
#[cfg(not(any(windows, target_os = "macos")))]
fn display_size(seen: Option<&Seen>, now: &[(u32, u32)]) -> Option<(u32, u32)> {
    let first = now.first().copied();
    match seen {
        Some((size, then)) if now.is_empty() || then == now => Some(*size),
        Some((size, then)) => then.iter().position(|m| m == size).and_then(|i| now.get(i).copied()).or(first),
        None => first.or(Some((1920, 1080))),
    }
}

/// Pixel size of the display the app records (for the settings summary); `None` when it cannot be found. Windows asks
/// the native engine (the one place here that looks at `engine`); elsewhere see `display_size`.
pub fn primary_size() -> Option<(u32, u32)> {
    #[cfg(windows)]
    {
        crate::engine::native::primary_size()
    }
    #[cfg(target_os = "macos")]
    {
        let r = macos::display::geometry(macos::display::main_id()).0;
        Some((r.w as u32, r.h as u32))
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let now = display_modes();
        display_size(STREAM_SIZE.lock().unwrap_or_else(|e| e.into_inner()).as_ref(), &now)
    }
}

#[cfg(all(test, not(any(windows, target_os = "macos"))))]
mod tests {
    use super::display_size;

    #[test]
    fn only_the_first_stream_size_is_kept() {
        super::note_stream_size((2560, 1440));
        super::note_stream_size((800, 600));
        assert_eq!(super::STREAM_SIZE.lock().unwrap().as_ref().map(|s| s.0), Some((2560, 1440)), "a resized window is not the display");
    }

    #[test]
    fn the_size_follows_a_resolution_change() {
        let (fhd, qhd, uhd) = ((1920, 1080), (2560, 1440), (3840, 2160));
        assert_eq!(display_size(None, &[]), Some(fhd), "the stand-in when nothing is known");
        assert_eq!(display_size(None, &[uhd]), Some(uhd), "the compositor's mode beats the stand-in");
        let seen = (qhd, vec![fhd, qhd]);
        assert_eq!(display_size(Some(&seen), &[]), Some(qhd), "no compositor answer: keep the stream's");
        assert_eq!(display_size(Some(&seen), &[fhd, qhd]), Some(qhd), "unchanged displays: the streamed one");
        assert_eq!(display_size(Some(&seen), &[fhd, uhd]), Some(uhd), "the streamed display changed mode");
        assert_eq!(display_size(Some(&seen), &[fhd]), Some(fhd), "the streamed display is gone");
    }
}

/// File-name suffix of an executable (`.exe` on Windows, none elsewhere).
pub fn exe_suffix() -> &'static str {
    if cfg!(windows) { ".exe" } else { "" }
}

/// Nobody can see this PC's screen (locked, blanked or asleep), as far as the OS can tell.
pub fn session_locked() -> bool {
    #[cfg(windows)]
    return win_overlay::session_locked();
    #[cfg(target_os = "macos")]
    return macos::windows::session_locked();
    #[cfg(target_os = "linux")]
    return linux::lock::session_locked();
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    false
}
