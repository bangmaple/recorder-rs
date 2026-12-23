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

/// The size of the first PipeWire stream the app received (Wayland); `primary_size` reports it from then on.
#[cfg(not(windows))]
pub fn note_stream_size(size: (u32, u32)) {
    let mut g = STREAM_SIZE.lock().unwrap_or_else(|e| e.into_inner());
    if g.is_none() && size.0 > 0 && size.1 > 0 {
        *g = Some(size);
    }
}

#[cfg(not(windows))]
static STREAM_SIZE: std::sync::Mutex<Option<(u32, u32)>> = std::sync::Mutex::new(None);

/// Pixel size of the display the app records (for the settings summary); `None` when it cannot be found. Windows asks
/// the native engine (the one place here that looks at `engine`); elsewhere a 1920x1080 stand-in until the first
/// PipeWire stream reports the real size (`note_stream_size`).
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
        STREAM_SIZE.lock().unwrap_or_else(|e| e.into_inner()).or(Some((1920, 1080)))
    }
}

#[cfg(all(test, not(any(windows, target_os = "macos"))))]
mod tests {
    #[test]
    fn primary_size_follows_the_first_stream_size() {
        assert_eq!(super::primary_size(), Some((1920, 1080)), "the stand-in until a stream was seen");
        super::note_stream_size((2560, 1440));
        assert_eq!(super::primary_size(), Some((2560, 1440)));
        super::note_stream_size((800, 600));
        assert_eq!(super::primary_size(), Some((2560, 1440)), "only the first stream counts: a resized window is not the display");
    }
}

/// File-name suffix of an executable (`.exe` on Windows, none elsewhere).
pub fn exe_suffix() -> &'static str {
    if cfg!(windows) { ".exe" } else { "" }
}
