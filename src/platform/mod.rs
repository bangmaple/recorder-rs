//! Narrow per-OS facades. Leaf module: nothing here refers back to `ui`, `engine` or `control` (one exception: `primary_size`).
//! Rule: a facade function has the same signature on every OS; the Windows backend is the old code moved verbatim,
//! the other OSes get a real implementation or an honest "unsupported" answer (see `caps`).
pub mod caps;
pub mod clipboard;
pub mod hotkey;
#[cfg(target_os = "linux")]
pub mod linux;
pub mod locale;
pub mod net;
pub mod open;
pub mod paths;
pub mod process;
pub mod single_instance;
pub mod thread;
pub mod volume;

/// Pixel size of the display the app records (for the settings summary); `None` when it cannot be found. Windows asks
/// the native engine (the one place here that looks at `engine`); elsewhere a 1920x1080 stand-in until the portal/
/// PipeWire backend can report the real size (L2.4).
pub fn primary_size() -> Option<(u32, u32)> {
    #[cfg(windows)]
    {
        crate::engine::native::primary_size()
    }
    #[cfg(not(windows))]
    {
        Some((1920, 1080))
    }
}

/// File-name suffix of an executable (`.exe` on Windows, none elsewhere).
pub fn exe_suffix() -> &'static str {
    if cfg!(windows) { ".exe" } else { "" }
}
