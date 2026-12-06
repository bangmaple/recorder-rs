//! Capability gating of the UI: one place turns `platform::caps::support(..)` into the `Caps` reason strings the Slint
//! controls read (`ui/caps.slint`). A non-empty string disables the control and is its hover hint; an empty one
//! leaves it alone, so on Windows (everything `Yes`) nothing changes.
//!
//! Adding a capability: a `Caps` property in `ui/caps.slint`, one arm in `publish` (and `shown` for the tests), one
//! row in `CONSUMERS` naming the control that reads it. The tests fail until all three exist.

use crate::{App, Caps};
use recorder::platform::caps::{self, Capability, Support};
use slint::{ComponentHandle, SharedString};

/// Which control reads which capability (documentation the test checks for completeness: a capability nobody reads
/// is a feature that is silently on or off).
#[cfg_attr(not(test), allow(dead_code))] // documentation, read by the completeness test
pub struct Consumer {
    pub cap: Capability,
    pub control: &'static str,
}

#[cfg_attr(not(test), allow(dead_code))]
pub const CONSUMERS: &[Consumer] = &[
    Consumer { cap: Capability::NativeEngine, control: "Video page: reason next to the Engine select" },
    Consumer { cap: Capability::DeviceCapture, control: "Home tile and toolbar segment: Device recording" },
    Consumer { cap: Capability::WebcamBubble, control: "Toolbar webcam toggle and Video page Webcam section" },
    Consumer { cap: Capability::MouseOverlay, control: "Toolbar clicks toggle and Video page Mouse section" },
    Consumer { cap: Capability::TextOverlay, control: "Toolbar text toggle and Video page Text section" },
    Consumer { cap: Capability::AreaCapture, control: "Home tile: Rectangle area" },
    Consumer { cap: Capability::WindowCapture, control: "Home tile: Specific window" },
    Consumer { cap: Capability::RegionScreenshot, control: "General page Screenshots row: reason under the shortcuts" },
    Consumer { cap: Capability::MeetingCapture, control: "Meetings page: Detect meetings switch and reason" },
    Consumer { cap: Capability::PerAppAudio, control: "Meetings page: Record only the meeting app's audio" },
    Consumer { cap: Capability::GameLibrary, control: "Home tile and toolbar segment: Game recording" },
    Consumer { cap: Capability::SelfUpdate, control: "General page update card text; `update::real_deps` turns the updater off" },
    Consumer { cap: Capability::RecIndicator, control: "Meetings page note; `indicator::open_real` refuses with the reason" },
];

/// The reason as shown: translated when it is a known msgid, empty for a supported feature.
fn text(s: Support) -> SharedString {
    match s {
        Support::Yes => SharedString::new(),
        Support::No(why) => recorder::i18n::tr_known(why).as_ref().into(),
    }
}

#[cfg(test)]
thread_local! {
    /// Tests: every capability `apply_with` has looked at on this thread.
    static CONSULTED: std::cell::RefCell<Vec<Capability>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Sets the reason of `c` on the `Caps` global.
fn publish(ui: &App, c: Capability, reason: SharedString) {
    let g = ui.global::<Caps>();
    match c {
        Capability::NativeEngine => g.set_native_engine_reason(reason),
        Capability::DeviceCapture => g.set_device_capture_reason(reason),
        Capability::WebcamBubble => g.set_webcam_bubble_reason(reason),
        Capability::MouseOverlay => g.set_mouse_overlay_reason(reason),
        Capability::TextOverlay => g.set_text_overlay_reason(reason),
        Capability::AreaCapture => g.set_area_capture_reason(reason),
        Capability::WindowCapture => g.set_window_capture_reason(reason),
        Capability::RegionScreenshot => g.set_region_screenshot_reason(reason),
        Capability::MeetingCapture => g.set_meeting_capture_reason(reason),
        Capability::PerAppAudio => g.set_per_app_audio_reason(reason),
        Capability::GameLibrary => g.set_game_library_reason(reason),
        Capability::SelfUpdate => g.set_self_update_reason(reason),
        Capability::RecIndicator => g.set_rec_indicator_reason(reason),
    }
}

/// What the UI currently shows for `c` (tests).
#[cfg(test)]
fn shown(ui: &App, c: Capability) -> SharedString {
    let g = ui.global::<Caps>();
    match c {
        Capability::NativeEngine => g.get_native_engine_reason(),
        Capability::DeviceCapture => g.get_device_capture_reason(),
        Capability::WebcamBubble => g.get_webcam_bubble_reason(),
        Capability::MouseOverlay => g.get_mouse_overlay_reason(),
        Capability::TextOverlay => g.get_text_overlay_reason(),
        Capability::AreaCapture => g.get_area_capture_reason(),
        Capability::WindowCapture => g.get_window_capture_reason(),
        Capability::RegionScreenshot => g.get_region_screenshot_reason(),
        Capability::MeetingCapture => g.get_meeting_capture_reason(),
        Capability::PerAppAudio => g.get_per_app_audio_reason(),
        Capability::GameLibrary => g.get_game_library_reason(),
        Capability::SelfUpdate => g.get_self_update_reason(),
        Capability::RecIndicator => g.get_rec_indicator_reason(),
    }
}

/// Asks `support` about every capability once and publishes the answers.
fn apply_with(ui: &App, support: impl Fn(Capability) -> Support) {
    for c in caps::ALL {
        publish(ui, c, text(support(c)));
        #[cfg(test)]
        CONSULTED.with(|v| v.borrow_mut().push(c));
    }
    // The engine select cannot grey out one item: a saved "native" pick must not survive where it cannot run.
    if matches!(support(Capability::NativeEngine), Support::No(_)) && ui.get_engine_index() == 1 {
        ui.set_engine_index(0);
    }
}

/// Once at wiring, after the settings are loaded (it may correct the engine pick).
pub fn wire(ui: &App) {
    apply_with(ui, caps::support);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::test_support::{install_platform, lang_lock};
    use std::collections::HashSet;

    fn app() -> App {
        install_platform();
        App::new().expect("app")
    }

    fn consulted() -> HashSet<Capability> {
        CONSULTED.with(|v| v.borrow().iter().copied().collect())
    }

    #[test]
    fn disabled_controls_show_their_reason() {
        let _l = lang_lock();
        let ui = app();
        for c in caps::ALL {
            assert_eq!(shown(&ui, c), "", "{c:?} starts as available");
        }
        // every capability off: each control gets its own non-empty reason
        apply_with(&ui, |c| match caps::support(c) {
            Support::No(r) => Support::No(r),
            Support::Yes => Support::No(Box::leak(format!("off {c:?}").into_boxed_str())),
        });
        let reasons: Vec<String> = caps::ALL.iter().map(|&c| shown(&ui, c).to_string()).collect();
        assert!(reasons.iter().all(|r| !r.trim().is_empty()), "{reasons:?}");
        assert_eq!(reasons.iter().collect::<HashSet<_>>().len(), reasons.len(), "reasons are told apart: {reasons:?}");
        // the real answers: a reason exactly where the OS says no, nothing where it says yes
        apply_with(&ui, caps::support);
        for c in caps::ALL {
            match caps::support(c) {
                Support::Yes => assert_eq!(shown(&ui, c), "", "{c:?}"),
                Support::No(r) => assert_eq!(shown(&ui, c), recorder::i18n::tr_known(r).as_ref(), "{c:?}"),
            }
        }
        // a supported feature clears an earlier reason
        apply_with(&ui, |_| Support::Yes);
        assert!(caps::ALL.iter().all(|&c| shown(&ui, c).is_empty()));
    }

    #[test]
    fn unsupported_native_engine_is_not_left_selected() {
        let ui = app();
        ui.set_engine_index(1);
        apply_with(&ui, |_| Support::Yes);
        assert_eq!(ui.get_engine_index(), 1, "kept where the engine works");
        apply_with(&ui, |c| if c == Capability::NativeEngine { Support::No("x") } else { Support::Yes });
        assert_eq!(ui.get_engine_index(), 0);
    }

    #[test]
    fn every_capability_has_a_ui_consumer() {
        let ui = app();
        CONSULTED.with(|v| v.borrow_mut().clear());
        wire(&ui);
        let seen = consulted();
        for c in caps::ALL {
            assert!(seen.contains(&c), "{c:?} was never consulted by the UI wiring");
            let rows = CONSUMERS.iter().filter(|r| r.cap == c).count();
            assert!(rows >= 1, "{c:?} has no row in CONSUMERS naming its control");
        }
        assert!(CONSUMERS.iter().all(|r| !r.control.trim().is_empty()));
        assert_eq!(CONSUMERS.iter().map(|r| r.cap).collect::<HashSet<_>>().len(), caps::ALL.len(), "no capability is listed for nobody");
    }
}
