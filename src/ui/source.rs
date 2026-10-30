//! Which capture source a recording uses: the record mode resolved against the system, and the per-origin rules.

use recorder::control::policy::Origin;
use recorder::engine::CaptureSource;
use recorder::settings::{AreaSel, RecordMode, Settings};

/// What REC must do for the chosen mode: record now, or open the UI that completes the choice first.
#[derive(Clone, Debug, PartialEq)]
#[allow(dead_code)] // the Open* arms are produced by the mode tasks (T6-T8, T13)
pub enum Need {
    Ready(CaptureSource),
    OpenSelector,
    OpenPicker,
    OpenDevice,
    OpenGames,
    Refuse(String),
}

/// The system facts `resolve` needs; tests use a fake.
#[allow(dead_code)] // called by the mode tasks
pub trait SourceSys {
    fn area(&self, a: &AreaSel) -> Option<(u64, [u32; 4])>;
    fn window(&self, exe: Option<&str>) -> Option<u64>;
    fn device_ok(&self, alt: &str) -> bool;
}

pub struct RealSys;

impl SourceSys for RealSys {
    fn area(&self, _a: &AreaSel) -> Option<(u64, [u32; 4])> {
        None
    }
    fn window(&self, _exe: Option<&str>) -> Option<u64> {
        None
    }
    fn device_ok(&self, alt: &str) -> bool {
        recorder::engine::ffmpeg_args::dshow_input(alt, None).is_ok()
    }
}

/// The source for a user recording in `mode`. Only Fullscreen exists so far: the other tiles stay disabled until
/// their task, so their arms are unreachable from the UI.
pub fn resolve(mode: RecordMode, s: &Settings, sys: &dyn SourceSys) -> Need {
    match mode {
        RecordMode::Fullscreen => Need::Ready(CaptureSource::Fullscreen),
        RecordMode::Device => match &s.device_video {
            Some(v) if sys.device_ok(v) => Need::Ready(CaptureSource::Device {
                video: v.clone(),
                audio: s.device_audio.clone().filter(|a| sys.device_ok(a)),
                fmt: s.device_format.clone(),
            }),
            _ => Need::OpenDevice,
        },
        RecordMode::Area | RecordMode::Window | RecordMode::Game | RecordMode::Audio => Need::Refuse("This record mode is not available yet".into()), // tr
    }
}

/// The status line after a recording of `src` ended; `alive_after`: its target still exists.
pub fn end_note(_src: &CaptureSource, _alive_after: bool) -> Option<&'static str> {
    None
}

/// `status` plus the dropped-frames note when a device recording lost frames.
pub fn with_dropped(status: String, src: Option<&CaptureSource>, dropped: bool) -> String {
    if dropped && matches!(src, Some(CaptureSource::Device { .. })) {
        format!("{status} · {}", recorder::capture::dshow::DROPPED_NOTE)
    } else {
        status
    }
}

/// Set when the saved device audio is left out because its name is unusable (resolve drops it silently otherwise).
pub fn audio_note(s: &Settings, sys: &dyn SourceSys) -> Option<&'static str> {
    let bad = s.record_mode == RecordMode::Device && s.device_audio.as_deref().is_some_and(|a| !sys.device_ok(a));
    bad.then_some("The saved device audio is not usable; recording without it") // tr
}

/// Agents and meetings always record Fullscreen and never switch on a camera; games get no overlays.
pub fn apply_origin_rules(s: &mut Settings, origin: Origin) {
    match origin {
        Origin::Agent | Origin::Meeting => {
            s.record_mode = RecordMode::Fullscreen;
            s.source = CaptureSource::Fullscreen;
            s.webcam = false;
        }
        Origin::Game => {
            s.clicks = false;
            s.text_overlay = false;
            s.webcam = false;
        }
        Origin::User => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unbuilt_modes_refuse_with_a_message() {
        for m in [RecordMode::Area, RecordMode::Window, RecordMode::Game, RecordMode::Audio] {
            assert!(matches!(resolve(m, &Settings::default(), &RealSys), Need::Refuse(t) if !t.is_empty()), "{m:?}");
        }
    }

    #[test]
    fn fullscreen_is_ready() {
        assert_eq!(resolve(RecordMode::Fullscreen, &Settings::default(), &RealSys), Need::Ready(CaptureSource::Fullscreen));
    }

    #[test]
    fn device_mode_needs_a_usable_device() {
        assert_eq!(resolve(RecordMode::Device, &Settings::default(), &RealSys), Need::OpenDevice);
        let mut s = Settings { device_video: Some("@v".into()), device_audio: Some("bad:a".into()), ..Settings::default() };
        assert_eq!(resolve(RecordMode::Device, &s, &RealSys), Need::Ready(CaptureSource::Device { video: "@v".into(), audio: None, fmt: None }));
        s.device_video = Some("a\"b".into());
        assert_eq!(resolve(RecordMode::Device, &s, &RealSys), Need::OpenDevice);
    }

    #[test]
    fn dropped_note_only_for_device_recordings() {
        let dev = CaptureSource::Device { video: "@v".into(), audio: None, fmt: None };
        assert!(with_dropped("Saved a".into(), Some(&dev), true).ends_with(recorder::capture::dshow::DROPPED_NOTE));
        assert_eq!(with_dropped("Saved a".into(), Some(&dev), false), "Saved a");
        assert_eq!(with_dropped("Saved a".into(), Some(&CaptureSource::Fullscreen), true), "Saved a");
    }

    #[test]
    fn invalid_saved_audio_is_reported() {
        let s = Settings { record_mode: RecordMode::Device, device_video: Some("@v".into()), device_audio: Some("bad:a".into()), ..Settings::default() };
        assert!(audio_note(&s, &RealSys).is_some());
        assert!(audio_note(&Settings { device_audio: Some("@a".into()), ..s }, &RealSys).is_none());
    }

    fn busy() -> Settings {
        Settings { record_mode: RecordMode::Window, source: CaptureSource::Window { hwnd: 7 }, webcam: true, clicks: true, text_overlay: true, ..Settings::default() }
    }

    #[test]
    fn agent_and_meeting_force_fullscreen_no_webcam() {
        for o in [Origin::Agent, Origin::Meeting] {
            let mut s = busy();
            apply_origin_rules(&mut s, o);
            assert_eq!((s.record_mode, s.source.clone(), s.webcam), (RecordMode::Fullscreen, CaptureSource::Fullscreen, false), "{o:?}");
            assert!(s.clicks && s.text_overlay, "overlays follow the user's settings ({o:?})");
        }
        let mut s = busy();
        apply_origin_rules(&mut s, Origin::User);
        assert_eq!(s, busy());
    }

    #[test]
    fn game_origin_gets_no_overlays() {
        let mut s = busy();
        apply_origin_rules(&mut s, Origin::Game);
        assert!(!s.clicks && !s.text_overlay && !s.webcam);
    }
}
