//! Per-source ffmpeg input argv. `ddagrab` holds the Windows strings (pure, compiled on every OS); the other
//! backends join as they land (X11 in L1.1, the PipeWire pipe in L2.4).
pub mod ddagrab;
pub mod pipe;
pub mod x11;

use super::ffmpeg_args::InputCaps;
use super::CaptureSource;
use crate::settings::GameCapture;

pub const NO_CAPTURE_BACKEND: &str = "No screen capture backend on this system"; // tr

pub fn for_source(src: &CaptureSource, fps: u32, caps: &InputCaps) -> Result<Vec<String>, String> {
    for_source_with(cfg!(windows), x11_display().as_deref(), src, fps, caps)
}

/// The X display this process can capture: `$DISPLAY` on Linux (Xwayland counts), None elsewhere.
pub fn x11_display() -> Option<String> {
    if cfg!(target_os = "linux") {
        std::env::var("DISPLAY").ok().filter(|d| !d.is_empty())
    } else {
        None
    }
}

/// Whether this process runs in a Wayland session (Linux only): `$XDG_SESSION_TYPE`, else a `$WAYLAND_DISPLAY` socket.
pub fn wayland_session() -> bool {
    cfg!(target_os = "linux")
        && forced_wayland(std::env::var("RECORDER_CAPTURE").ok().as_deref()).unwrap_or_else(|| wayland_session_from(std::env::var("XDG_SESSION_TYPE").ok().as_deref(), std::env::var("WAYLAND_DISPLAY").ok().as_deref()))
}

/// `$RECORDER_CAPTURE`: `x11` records the screen through X (Xwayland) even in a Wayland session, `portal` forces the portal.
pub(crate) fn forced_wayland(v: Option<&str>) -> Option<bool> {
    match v {
        Some("x11") => Some(false),
        Some("portal") => Some(true),
        _ => None,
    }
}

pub(crate) fn wayland_session_from(session_type: Option<&str>, wayland_display: Option<&str>) -> bool {
    match session_type {
        Some("wayland") => true,
        Some(t) if !t.is_empty() => false,
        _ => wayland_display.is_some_and(|d| !d.is_empty()),
    }
}

pub const BAD_DISPLAY: &str = "The X display name is not usable for capture"; // tr

/// A display ffmpeg can take as `-i host:D.S`: no `+` (that starts the offset), no whitespace or control characters.
fn valid_display(d: &str) -> bool {
    !d.is_empty() && d.len() <= 256 && d.contains(':') && !d.chars().any(|c| c == '+' || c == ',' || c.is_whitespace() || c.is_control())
}

/// `for_source_on` plus the X display (None = no X server reachable).
pub(crate) fn for_source_with(windows: bool, display: Option<&str>, src: &CaptureSource, fps: u32, caps: &InputCaps) -> Result<Vec<String>, String> {
    if windows || *src == CaptureSource::AudioOnly {
        return ddagrab::input_args(src, fps, caps);
    }
    match (display, src) {
        (Some(d), CaptureSource::Fullscreen) if valid_display(d) => Ok(x11::input(d, fps, None, true)),
        (Some(d), CaptureSource::Fullscreen) => {
            let _ = d;
            Err(BAD_DISPLAY.into())
        }
        _ => Err(NO_CAPTURE_BACKEND.into()),
    }
}

pub fn for_game(g: &GameCapture, fps: u32, caps: &InputCaps) -> Result<Vec<String>, String> {
    for_game_on(cfg!(windows), g, fps, caps)
}

// The audio pipe is the same on every OS; every other arm needs a capture backend of the running OS.
#[cfg(test)]
pub(crate) fn for_source_on(windows: bool, src: &CaptureSource, fps: u32, caps: &InputCaps) -> Result<Vec<String>, String> {
    if windows || *src == CaptureSource::AudioOnly {
        ddagrab::input_args(src, fps, caps)
    } else {
        Err(NO_CAPTURE_BACKEND.into())
    }
}

pub(crate) fn for_game_on(windows: bool, g: &GameCapture, fps: u32, caps: &InputCaps) -> Result<Vec<String>, String> {
    if windows {
        ddagrab::game(g, fps, caps)
    } else {
        Err(NO_CAPTURE_BACKEND.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::DevFmt;

    #[test]
    fn wayland_session_detection() {
        assert!(wayland_session_from(Some("wayland"), None), "the session type decides first");
        assert!(wayland_session_from(Some("wayland"), Some("wayland-0")));
        assert!(!wayland_session_from(Some("x11"), Some("wayland-0")), "an X11 session with a stray socket is X11");
        assert!(!wayland_session_from(Some("x11"), None));
        assert!(wayland_session_from(None, Some("wayland-0")), "no session type: the socket tells");
        assert!(!wayland_session_from(None, Some("")));
        assert!(!wayland_session_from(None, None));
        assert!(!wayland_session_from(Some("tty"), None));
    }

    #[test]
    fn recorder_capture_overrides_the_session() {
        assert_eq!(forced_wayland(Some("x11")), Some(false));
        assert_eq!(forced_wayland(Some("portal")), Some(true));
        assert_eq!(forced_wayland(Some("")), None);
        assert_eq!(forced_wayland(Some("nonsense")), None);
        assert_eq!(forced_wayland(None), None);
    }

    const GFX: InputCaps = InputCaps { gfxcapture: true, window_on_primary: Some((8, 16, 640, 480)) };
    const FALLBACK: InputCaps = InputCaps { gfxcapture: false, window_on_primary: Some((100, 50, 1281, 721)) };

    fn dev(video: &str, audio: Option<&str>, fmt: Option<DevFmt>) -> CaptureSource {
        CaptureSource::Device { video: video.into(), audio: audio.map(String::from), fmt }
    }

    fn windows_cases() -> Vec<(&'static str, CaptureSource, u32, InputCaps, &'static str)> {
        let mjpeg = DevFmt { w: 1920, h: 1080, fps: 60, codec: "mjpeg".into() };
        vec![
            ("fullscreen", CaptureSource::Fullscreen, 60, InputCaps::default(), "-f lavfi -i ddagrab=output_idx=0:framerate=60"),
            ("area", CaptureSource::Area { hmonitor: 65537, crop: [10, 20, 30, 40] }, 30, GFX, "-f lavfi -i gfxcapture=hmonitor=65537:crop_left=10:crop_top=20:crop_right=30:crop_bottom=40:max_framerate=30:capture_cursor=1,fps=30"),
            ("window gfxcapture", CaptureSource::Window { hwnd: 4242 }, 60, GFX, "-f lavfi -i gfxcapture=hwnd=4242:max_framerate=60:capture_cursor=1,fps=60"),
            ("window ddagrab fallback", CaptureSource::Window { hwnd: 1 }, 60, FALLBACK, "-f lavfi -i ddagrab=output_idx=0:framerate=60:offset_x=100:offset_y=50:video_size=1280x720"),
            ("dshow mjpeg with audio", dev("@device_pnp_x", Some("@device_cm_y"), Some(mjpeg)), 60, GFX, "-f dshow -rtbufsize 512M -thread_queue_size 1024 -video_size 1920x1080 -framerate 60 -vcodec mjpeg -i video=@device_pnp_x:audio=@device_cm_y"),
            ("dshow bare", dev("@v", None, None), 60, GFX, "-f dshow -rtbufsize 512M -thread_queue_size 1024 -i video=@v"),
            ("audio only", CaptureSource::AudioOnly, 60, GFX, "-f f32le -ar 48000 -ac 2 -i pipe:0"),
        ]
    }

    #[test]
    fn windows_arms_equal_previous_strings() {
        for (name, src, fps, caps, want) in windows_cases() {
            assert_eq!(for_source_on(true, &src, fps, &caps).map(|a| a.join(" ")), Ok(want.to_string()), "{name}");
        }
        let game = |window, out_size| GameCapture { hwnd: 4242, window, monitor_idx: 1, out_size };
        let g = |g: GameCapture, fps, caps: &InputCaps| for_game_on(true, &g, fps, caps).map(|a| a.join(" "));
        assert_eq!(g(game(true, Some((1920, 1080))), 60, &GFX), Ok("-f lavfi -i gfxcapture=hwnd=4242:max_framerate=60:width=1920:height=1080:resize_mode=scale_aspect,fps=60".into()));
        assert_eq!(g(game(true, None), 30, &GFX), Ok("-f lavfi -i gfxcapture=hwnd=4242:max_framerate=30,fps=30".into()));
        assert_eq!(g(game(false, None), 60, &FALLBACK), Ok("-f lavfi -i ddagrab=output_idx=0:framerate=60:offset_x=100:offset_y=50:video_size=1280x720".into()));
    }

    #[test]
    fn windows_refusals_keep_their_reasons() {
        let no = InputCaps::default();
        let area = CaptureSource::Area { hmonitor: 1, crop: [0; 4] };
        assert_eq!(for_source_on(true, &area, 60, &no), Err(crate::engine::ffmpeg_args::NO_GFX_AREA.into()));
        assert_eq!(for_source_on(true, &CaptureSource::Window { hwnd: 1 }, 60, &no), Err(crate::engine::ffmpeg_args::NO_GFX_WINDOW.into()));
        assert!(for_source_on(true, &dev("a:b", None, None), 60, &no).is_err());
    }

    #[test]
    fn non_windows_gets_a_reason() {
        for (name, src, fps, caps, _) in windows_cases() {
            let got = for_source_on(false, &src, fps, &caps);
            if src == CaptureSource::AudioOnly {
                // the audio pipe is the same on every OS
                assert_eq!(got.map(|a| a.join(" ")), Ok("-f f32le -ar 48000 -ac 2 -i pipe:0".into()), "{name}");
            } else {
                assert_eq!(got, Err(NO_CAPTURE_BACKEND.to_string()), "{name}");
            }
        }
        let g = GameCapture { hwnd: 1, window: true, monitor_idx: 0, out_size: None };
        assert_eq!(for_game_on(false, &g, 60, &GFX), Err(NO_CAPTURE_BACKEND.to_string()));
    }

    #[test]
    fn video_input_x11_selected_on_linux_when_display_set() {
        let full = |d: Option<&str>, src: &CaptureSource| for_source_with(false, d, src, 30, &InputCaps::default());
        assert_eq!(full(Some(":0"), &CaptureSource::Fullscreen).map(|a| a.join(" ")), Ok("-f x11grab -framerate 30 -draw_mouse 1 -i :0.0".into()));
        assert_eq!(full(None, &CaptureSource::Fullscreen), Err(NO_CAPTURE_BACKEND.to_string()));
        // a display that could smuggle an offset or a control character is refused, not passed to ffmpeg
        assert!(full(Some(":0+5,5"), &CaptureSource::Fullscreen).is_err());
        assert!(full(Some(""), &CaptureSource::Fullscreen).is_err());
        assert!(full(Some(":0\n"), &CaptureSource::Fullscreen).is_err());
        // the audio pipe stays the same; Windows ignores the display
        assert_eq!(full(Some(":0"), &CaptureSource::AudioOnly).map(|a| a.join(" ")), Ok("-f f32le -ar 48000 -ac 2 -i pipe:0".into()));
        assert!(for_source_with(true, Some(":0"), &CaptureSource::Fullscreen, 60, &InputCaps::default()).unwrap()[3].starts_with("ddagrab"));
    }

    #[test]
    fn the_public_entry_follows_the_os() {
        let got = for_source(&CaptureSource::Fullscreen, 60, &InputCaps::default());
        if cfg!(windows) {
            assert_eq!(got.map(|a| a.join(" ")), Ok("-f lavfi -i ddagrab=output_idx=0:framerate=60".into()));
        } else if x11_display().is_some() {
            // a Linux session with an X server (Xwayland included) captures through x11grab
            assert_eq!(got.map(|a| a[1].clone()), Ok("x11grab".into()));
        } else {
            assert_eq!(got, Err(NO_CAPTURE_BACKEND.to_string()));
        }
    }
}
