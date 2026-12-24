//! Capability registry: the 13 features that exist only on Windows today and what to tell the user elsewhere.
//! `ui` reads `support()` once at wiring: a `No` disables the control and the label shows the reason.

/// Features that need a Windows-only backend.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Capability {
    NativeEngine,
    DeviceCapture,
    WebcamBubble,
    MouseOverlay,
    TextOverlay,
    AreaCapture,
    WindowCapture,
    RegionScreenshot,
    MeetingCapture,
    PerAppAudio,
    GameLibrary,
    SelfUpdate,
    RecIndicator,
}

/// `No` carries a translated-at-display msgid (`tr(reason)`), never a finished sentence built at runtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Support {
    Yes,
    No(&'static str),
}

pub const ALL: [Capability; 13] = [
    Capability::NativeEngine,
    Capability::DeviceCapture,
    Capability::WebcamBubble,
    Capability::MouseOverlay,
    Capability::TextOverlay,
    Capability::AreaCapture,
    Capability::WindowCapture,
    Capability::RegionScreenshot,
    Capability::MeetingCapture,
    Capability::PerAppAudio,
    Capability::GameLibrary,
    Capability::SelfUpdate,
    Capability::RecIndicator,
];

const R_NATIVE_ENGINE: &str = "The native engine is only available on Windows"; // tr
const R_DEVICE_CAPTURE: &str = "Camera and HDMI capture is only available on Windows"; // tr
const R_WEBCAM_BUBBLE: &str = "The webcam bubble is only available on Windows"; // tr
const R_MOUSE_OVERLAY: &str = "Mouse highlights are only available on Windows"; // tr
const R_TEXT_OVERLAY: &str = "Text overlays are only available on Windows"; // tr
const R_AREA_CAPTURE: &str = "Recording an area is only available on Windows"; // tr
const R_WINDOW_CAPTURE: &str = "Recording a single window is only available on Windows"; // tr
const R_REGION_SCREENSHOT: &str = "Region screenshots are not available in this app"; // tr
const R_WINDOW_WAYLAND: &str = "Recording a single window needs a Wayland session"; // tr
const R_MEETING_CAPTURE: &str = "Meeting recording is only available on Windows"; // tr
const R_PER_APP_AUDIO: &str = "Per-app audio is only available on Windows"; // tr
const R_GAME_LIBRARY: &str = "The game library is only available on Windows"; // tr
const R_SELF_UPDATE: &str = "Updates come from your package manager"; // tr
const R_REC_INDICATOR: &str = "No recording indicator here: you are always asked first, and a browser using the microphone may not be Google Meet"; // tr

/// The reason shown when `c` is unavailable (also compiled on Windows so the table is tested everywhere).
fn reason(c: Capability) -> &'static str {
    match c {
        Capability::NativeEngine => R_NATIVE_ENGINE,
        Capability::DeviceCapture => R_DEVICE_CAPTURE,
        Capability::WebcamBubble => R_WEBCAM_BUBBLE,
        Capability::MouseOverlay => R_MOUSE_OVERLAY,
        Capability::TextOverlay => R_TEXT_OVERLAY,
        Capability::AreaCapture => R_AREA_CAPTURE,
        Capability::WindowCapture => R_WINDOW_CAPTURE,
        Capability::RegionScreenshot => R_REGION_SCREENSHOT,
        Capability::MeetingCapture => R_MEETING_CAPTURE,
        Capability::PerAppAudio => R_PER_APP_AUDIO,
        Capability::GameLibrary => R_GAME_LIBRARY,
        Capability::SelfUpdate => R_SELF_UPDATE,
        Capability::RecIndicator => R_REC_INDICATOR,
    }
}

/// The reason on Linux: on X11 a window cannot be picked at all (the portal only answers in a Wayland session).
fn linux_reason(c: Capability, wayland: bool) -> &'static str {
    if c == Capability::WindowCapture && !wayland { R_WINDOW_WAYLAND } else { reason(c) }
}

/// Where the X11 strip (`recorder-gpui`'s `strip_x11`) was seen on top: GNOME, through XWayland or a plain X session.
fn linux_strip(desktop: Option<&str>, display: Option<&str>) -> bool {
    desktop.is_some_and(|d| d.split(':').any(|p| p == "GNOME")) && display.is_some_and(|d| !d.is_empty())
}

/// Only the GPUI app has that strip.
fn strip_here() -> bool {
    let var = |n| std::env::var(n).ok();
    cfg!(all(target_os = "linux", feature = "gpui-ui")) && linux_strip(var("XDG_CURRENT_DESKTOP").as_deref(), var("DISPLAY").as_deref())
}

/// Windows supports everything; Linux also detects meetings and records one app's audio (PipeWire); elsewhere each feature answers with its reason. Later tasks narrow this per OS
/// (for example a Linux backend that implements `AreaCapture`) by changing this one function.
pub fn support(c: Capability) -> Support {
    if cfg!(windows) || (cfg!(target_os = "linux") && linux_has(c)) || mac_has(c) {
        Support::Yes
    } else if cfg!(target_os = "macos") {
        Support::No(super::macos::caps_reason(c))
    } else if cfg!(target_os = "linux") {
        Support::No(linux_reason(c, crate::engine::video_input::wayland_session()))
    } else {
        Support::No(reason(c))
    }
}

fn linux_has(c: Capability) -> bool {
    let gpui = cfg!(feature = "gpui-ui");
    match c {
        Capability::MeetingCapture | Capability::PerAppAudio => true,
        Capability::RecIndicator => strip_here(),
        // the portal picks the window, so only a Wayland session has one to ask for
        Capability::WindowCapture => gpui && crate::engine::video_input::wayland_session(),
        Capability::RegionScreenshot => gpui,
        // only an AppImage can replace itself; rpm and source builds are updated by their package manager
        Capability::SelfUpdate => crate::update::install::self_update_target().is_some(),
        _ => false,
    }
}

/// macOS records one window and, with the GPUI selector, an area; the GPUI app takes region screenshots and has the recording strip; the Slint
/// app has no selector there and was never tried with any of them, so only a build with the GPUI UI says so. Meeting
/// recording needs that strip and macOS 14.2 (who uses the microphone is read from CoreAudio's process objects); one
/// app's sound needs only macOS 14.2 (process taps), in either UI.
fn mac_has(c: Capability) -> bool {
    let gpui = cfg!(all(target_os = "macos", feature = "gpui-ui"));
    gpui && matches!(c, Capability::AreaCapture | Capability::WindowCapture | Capability::RegionScreenshot | Capability::RecIndicator)
        || gpui && c == Capability::MeetingCapture && mac_taps()
        || c == Capability::PerAppAudio && mac_taps()
}

#[cfg(target_os = "macos")]
fn mac_taps() -> bool {
    super::macos::tap::available()
}

#[cfg(not(target_os = "macos"))]
fn mac_taps() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn meeting_capture_on_macos_needs_the_strip_and_process_objects() {
        let mac = cfg!(all(target_os = "macos", feature = "gpui-ui")) && mac_taps();
        assert_eq!(support(Capability::MeetingCapture) == Support::Yes, !cfg!(target_os = "macos") || mac);
        // no strip there, and the page says what that and a browser call mean
        if cfg!(target_os = "linux") && !strip_here() {
            let Support::No(why) = support(Capability::RecIndicator) else { panic!("no strip on Linux") };
            assert!(why.contains("asked first") && why.contains("browser"), "{why}");
        }
    }

    #[test]
    fn per_app_audio_works_on_linux_and_on_a_mac_with_process_taps() {
        let expected = !cfg!(target_os = "macos") || mac_taps();
        assert_eq!(support(Capability::PerAppAudio) == Support::Yes, expected);
    }

    #[test]
    fn the_gpui_app_on_macos_has_a_recording_strip() {
        assert_eq!(mac_has(Capability::RecIndicator), cfg!(all(target_os = "macos", feature = "gpui-ui")));
    }

    #[test]
    fn a_linux_strip_needs_the_gpui_app_on_gnome_with_an_x_server() {
        assert!(linux_strip(Some("GNOME"), Some(":0")));
        assert!(linux_strip(Some("ubuntu:GNOME"), Some(":1")));
        // never seen covering anything there, so not offered: unattended starts are refused
        assert!(!linux_strip(Some("KDE"), Some(":0")));
        assert!(!linux_strip(Some("sway"), Some(":0")));
        assert!(!linux_strip(None, Some(":0")));
        assert!(!linux_strip(Some("GNOME"), None));
        assert!(!linux_strip(Some("GNOME"), Some("")));
    }

    #[test]
    fn windows_supports_all() {
        if !cfg!(windows) {
            return;
        }
        for c in ALL {
            assert_eq!(support(c), Support::Yes, "{c:?}");
        }
    }

    #[test]
    fn wave1_capabilities() {
        let gpui = cfg!(feature = "gpui-ui");
        if cfg!(target_os = "linux") {
            assert_eq!(linux_has(Capability::WindowCapture), gpui && crate::engine::video_input::wayland_session());
            assert_eq!(linux_has(Capability::RegionScreenshot), gpui);
            assert_eq!(linux_has(Capability::SelfUpdate), crate::update::install::self_update_target().is_some());
        }
        assert_eq!(mac_has(Capability::RegionScreenshot), cfg!(all(target_os = "macos", feature = "gpui-ui")));
        assert!(!mac_has(Capability::SelfUpdate));
    }

    #[test]
    fn linux_off_wayland_says_a_window_needs_it() {
        assert_eq!(linux_reason(Capability::WindowCapture, false), "Recording a single window needs a Wayland session");
        assert_eq!(linux_reason(Capability::WindowCapture, true), reason(Capability::WindowCapture));
        // no longer true anywhere: Linux and macOS take region shots
        assert!(!reason(Capability::RegionScreenshot).contains("Windows"));
    }

    #[test]
    fn others_give_a_non_empty_reason_each() {
        for c in ALL {
            match support(c) {
                Support::Yes => assert!(cfg!(windows) || (cfg!(target_os = "linux") && linux_has(c)) || mac_has(c), "{c:?} is Yes off Windows"),
                Support::No(r) => {
                    assert!(!cfg!(windows), "{c:?} is No on Windows");
                    assert!(!r.trim().is_empty(), "{c:?}");
                }
            }
        }
        // the table itself is complete on every OS, Windows included
        for c in ALL {
            assert!(!reason(c).trim().is_empty(), "{c:?}");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_answers_with_its_own_reasons() {
        for c in ALL {
            let want = if mac_has(c) { Support::Yes } else { Support::No(crate::platform::macos::caps_reason(c)) };
            assert_eq!(support(c), want, "{c:?}");
        }
    }

    #[test]
    fn reasons_are_unique() {
        let all: HashSet<Capability> = ALL.into_iter().collect();
        assert_eq!(all.len(), 13, "ALL lists every capability once");
        let reasons: HashSet<&str> = ALL.into_iter().map(reason).collect();
        assert_eq!(reasons.len(), 13);
    }
}
