//! macOS backends behind the platform facade (screen and sound capture through ScreenCaptureKit and AudioQueue;
//! hotkeys are still stubs).
//! Compiled on every OS so the pure parts are tested on the Linux and Windows gates; only macOS calls `apple_languages`.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]
use super::caps::Capability;
pub mod pure;
pub mod screencapture;
#[cfg(target_os = "macos")]
pub mod display;
#[cfg(target_os = "macos")]
pub(crate) mod audio;
#[cfg(target_os = "macos")]
pub(crate) mod sck;
#[cfg(target_os = "macos")]
pub mod windows;
#[cfg(target_os = "macos")]
pub(crate) mod tap;

/// What this process may capture now: (the screen and system sound, the microphone's `AVAuthorizationStatus`: 3 is
/// allowed). Reading it never prompts.
#[cfg(target_os = "macos")]
pub fn permissions() -> (bool, i64) {
    (objc2_core_graphics::CGPreflightScreenCaptureAccess(), audio::mic_status())
}

/// The marker that the screen prompt was already asked for: macOS shows it once and has no call that says so.
#[cfg(target_os = "macos")]
fn asked_marker() -> std::path::PathBuf {
    crate::platform::paths::config_file("screen-asked")
}

/// Shows the system's Screen Recording prompt, if it was never answered; true: already allowed.
#[cfg(target_os = "macos")]
pub(crate) fn request_screen() -> bool {
    let marker = asked_marker();
    if let Some(dir) = marker.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(marker, []);
    objc2_core_graphics::CGRequestScreenCaptureAccess()
}

/// What the permission buttons show now; `screen_at_start`: what the first call of this run answered.
#[cfg(target_os = "macos")]
pub fn grants(screen_at_start: Option<bool>) -> pure::Grants {
    let (screen, mic) = permissions();
    pure::Grants { screen, screen_at_start: screen_at_start.unwrap_or(screen), screen_asked: asked_marker().exists(), mic }
}

/// A permission button was clicked: the system's prompt, or the matching System Settings pane.
#[cfg(target_os = "macos")]
pub fn ask(a: pure::Ask) {
    let pane = match a {
        pure::Ask::ScreenPrompt => {
            request_screen();
            return;
        }
        pure::Ask::MicPrompt => return audio::request_mic(),
        pure::Ask::ScreenSettings => "Privacy_ScreenCapture",
        pure::Ask::MicSettings => "Privacy_Microphone",
    };
    let url = format!("x-apple.systempreferences:com.apple.preference.security?{pane}");
    if let Err(e) = std::process::Command::new("/usr/bin/open").arg(url).stdin(std::process::Stdio::null()).status() {
        eprintln!("cannot open System Settings: {e}");
    }
}

/// The reason shown on macOS when `c` is unavailable (msgids: translated at display with `tr`).
pub fn caps_reason(c: Capability) -> &'static str {
    match c {
        Capability::NativeEngine => "The native engine is not available on macOS", // tr
        Capability::DeviceCapture => "Camera and HDMI capture is not available on macOS yet", // tr
        Capability::WebcamBubble => "The webcam bubble is not available on macOS yet", // tr
        Capability::MouseOverlay => "Mouse highlights are not available on macOS yet", // tr
        Capability::TextOverlay => "Text overlays are not available on macOS yet", // tr
        Capability::AreaCapture => "Recording an area is not available on macOS yet", // tr
        Capability::WindowCapture => "Recording a single window is not available on macOS yet", // tr
        Capability::RegionScreenshot => "Region screenshots are not available on macOS yet", // tr
        Capability::MeetingCapture => "Meeting recording is not available on macOS yet", // tr
        Capability::PerAppAudio => "Per-app audio is not available on macOS yet", // tr
        Capability::GameLibrary => "The game library is not available on macOS", // tr
        Capability::SelfUpdate => "Self-update is not available on macOS yet", // tr
        Capability::RecIndicator => "The recording indicator is not available on macOS yet", // tr
    }
}

/// Language tags out of `defaults read -g AppleLanguages` (a plist-style list), best first. Anything that is not a
/// quoted language tag is ignored, so an error message parses to an empty list.
pub fn parse_apple_languages(out: &str) -> Vec<String> {
    out.lines()
        .filter_map(|l| {
            let t = l.trim().trim_end_matches(',').trim().strip_prefix('"')?.strip_suffix('"')?;
            let ok = !t.is_empty() && t.len() <= 35 && t.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
            ok.then(|| t.replace('_', "-"))
        })
        .collect()
}

/// The system language list (`/usr/bin/defaults`, fixed path); empty when it cannot be read.
pub fn apple_languages() -> Vec<String> {
    std::process::Command::new("/usr/bin/defaults")
        .args(["read", "-g", "AppleLanguages"])
        .stdin(std::process::Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| parse_apple_languages(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::caps::ALL;
    use std::collections::HashSet;

    #[test]
    fn every_capability_has_a_macos_reason() {
        for c in ALL {
            assert!(!caps_reason(c).trim().is_empty(), "{c:?}");
        }
        let n: HashSet<&str> = ALL.into_iter().map(caps_reason).collect();
        assert_eq!(n.len(), ALL.len(), "reasons are unique");
    }

    #[test]
    fn self_update_does_not_point_at_a_package_manager() {
        assert!(!caps_reason(Capability::SelfUpdate).contains("package manager"));
    }

    #[test]
    fn apple_languages_list_is_parsed_in_order() {
        let out = "(\n    \"en-GB\",\n    \"fr-FR\",\n    \"zh-Hans-CN\"\n)\n";
        assert_eq!(parse_apple_languages(out), ["en-GB", "fr-FR", "zh-Hans-CN"]);
    }

    #[test]
    fn apple_languages_garbage_gives_empty() {
        assert!(parse_apple_languages("").is_empty());
        assert!(parse_apple_languages("The domain/default pair does not exist").is_empty());
        assert!(parse_apple_languages("(\n    \"bad tag!\"\n)").is_empty());
    }
}
