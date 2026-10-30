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
    fn area(&self, a: &AreaSel) -> Option<(u64, [u32; 4])> {
        super::area_select::saved_rect(a).map(|(h, mon, r)| (h, recorder::capture::area::crop_for(mon, r)))
    }
    fn window(&self, _exe: Option<&str>) -> Option<u64> {
        None
    }
    fn device_ok(&self, _alt: &str) -> bool {
        false
    }
}

/// The source for a user recording in `mode`. Only Fullscreen exists so far: the other tiles stay disabled until
/// their task, so their arms are unreachable from the UI.
pub fn resolve(mode: RecordMode, s: &Settings, sys: &dyn SourceSys) -> Need {
    match mode {
        RecordMode::Fullscreen => Need::Ready(CaptureSource::Fullscreen),
        // no saved area, or its monitor is gone or changed: choose again
        RecordMode::Area => match s.area.as_ref().and_then(|a| sys.area(a)) {
            Some((hmonitor, crop)) => Need::Ready(CaptureSource::Area { hmonitor, crop }),
            None => Need::OpenSelector,
        },
        RecordMode::Window | RecordMode::Device | RecordMode::Game | RecordMode::Audio => Need::Refuse("This record mode is not available yet".into()), // tr
    }
}

/// The status line after a recording of `src` ended; `alive_after`: its target still exists.
pub fn end_note(_src: &CaptureSource, _alive_after: bool) -> Option<&'static str> {
    None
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
        for m in [RecordMode::Window, RecordMode::Device, RecordMode::Game, RecordMode::Audio] {
            assert!(matches!(resolve(m, &Settings::default(), &RealSys), Need::Refuse(t) if !t.is_empty()), "{m:?}");
        }
    }

    #[test]
    fn fullscreen_is_ready() {
        assert_eq!(resolve(RecordMode::Fullscreen, &Settings::default(), &RealSys), Need::Ready(CaptureSource::Fullscreen));
    }

    struct OneArea;
    impl SourceSys for OneArea {
        fn area(&self, a: &AreaSel) -> Option<(u64, [u32; 4])> {
            (a.monitor == "D1").then_some((9, [1, 2, 3, 4]))
        }
        fn window(&self, _: Option<&str>) -> Option<u64> {
            None
        }
        fn device_ok(&self, _: &str) -> bool {
            false
        }
    }

    #[test]
    fn area_uses_the_saved_area_or_opens_the_selector() {
        let a = |m: &str| Settings { area: Some(AreaSel { monitor: m.into(), x: 0, y: 0, w: 640, h: 360, mon_w: 0, mon_h: 0 }), ..Settings::default() };
        assert_eq!(resolve(RecordMode::Area, &a("D1"), &OneArea), Need::Ready(CaptureSource::Area { hmonitor: 9, crop: [1, 2, 3, 4] }));
        assert_eq!(resolve(RecordMode::Area, &a("D2"), &OneArea), Need::OpenSelector, "monitor gone");
        assert_eq!(resolve(RecordMode::Area, &Settings::default(), &OneArea), Need::OpenSelector, "nothing saved");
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
