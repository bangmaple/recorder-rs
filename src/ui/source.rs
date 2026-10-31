//! Which capture source a recording uses: the record mode resolved against the system, and the per-origin rules.

use recorder::control::policy::Origin;
use recorder::capture::windows::{WINDOW_BLOCKS, WINDOW_CLOSED};
use recorder::engine::CaptureSource;
use recorder::settings::{AreaSel, AudioSource, RecordMode, Settings};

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
    fn window(&self, exe: Option<&str>) -> Option<u64> {
        #[cfg(test)]
        if let Some(f) = fake().as_ref() {
            return f.window;
        }
        super::window_pick::current(exe?)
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
        // no saved area, or its monitor is gone or changed: choose again
        RecordMode::Area => match s.area.as_ref().and_then(|a| sys.area(a)) {
            Some((hmonitor, crop)) => Need::Ready(CaptureSource::Area { hmonitor, crop }),
            None => Need::OpenSelector,
        },
        RecordMode::Window => match sys.window(s.window_exe.as_deref()) {
            Some(hwnd) => Need::Ready(CaptureSource::Window { hwnd }),
            // never chosen, closed, minimised or its handle reused by another app: choose again
            None => Need::OpenPicker,
        },
        RecordMode::Device => match &s.device_video {
            Some(v) if sys.device_ok(v) => Need::Ready(CaptureSource::Device {
                video: v.clone(),
                audio: s.device_audio.clone().filter(|a| sys.device_ok(a)),
                fmt: s.device_format.clone(),
            }),
            _ => Need::OpenDevice,
        },
        RecordMode::Audio if s.audio == AudioSource::None => Need::Refuse(recorder::i18n::tr_known(recorder::engine::ffmpeg_args::NO_AUDIO_SOURCE).into_owned()),
        RecordMode::Audio => Need::Ready(CaptureSource::AudioOnly),
        RecordMode::Game => Need::Refuse("This record mode is not available yet".into()), // tr
    }
}

/// The status line after a recording of `src` ended; `alive_after`: its target still exists.
pub fn end_note(src: &CaptureSource, alive_after: bool) -> Option<&'static str> {
    match src {
        CaptureSource::Window { .. } if !alive_after => Some(WINDOW_CLOSED),
        _ => None,
    }
}

/// Whether the target of `src` still exists after the capture ended (only a window can go away).
pub fn target_alive(src: &CaptureSource) -> bool {
    #[cfg(test)]
    if let Some(f) = fake().as_ref() {
        return f.alive;
    }
    match src {
        CaptureSource::Window { hwnd } => recorder::capture::windows::is_window(*hwnd),
        _ => true,
    }
}

/// The status note at start: a window that excludes itself from capture still records (advisory only).
pub fn start_note(src: &CaptureSource) -> Option<String> {
    let CaptureSource::Window { hwnd } = src else { return None };
    #[cfg(test)]
    if let Some(f) = fake().as_ref() {
        return f.blocks.then(|| recorder::i18n::tr_known(WINDOW_BLOCKS).into_owned());
    }
    (recorder::capture::windows::blocks_capture(*hwnd) == Some(true)).then(|| recorder::i18n::tr_known(WINDOW_BLOCKS).into_owned())
}

/// Test stand-in for the desktop: read on the UI thread and the start worker, so a process-wide slot (tests that set
/// it hold `test_support::pump_lock`).
#[cfg(test)]
#[derive(Clone, Copy)]
pub struct FakeWin {
    pub window: Option<u64>,
    pub alive: bool,
    pub blocks: bool,
}

#[cfg(test)]
pub static FAKE: std::sync::Mutex<Option<FakeWin>> = std::sync::Mutex::new(None);

#[cfg(test)]
fn fake() -> std::sync::MutexGuard<'static, Option<FakeWin>> {
    FAKE.lock().unwrap_or_else(|e| e.into_inner())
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
        assert!(matches!(resolve(RecordMode::Game, &Settings::default(), &RealSys), Need::Refuse(t) if !t.is_empty()));
    }

    #[test]
    fn refuses_without_any_sound_source() {
        let s = Settings { audio: AudioSource::None, ..Settings::default() };
        assert_eq!(resolve(RecordMode::Audio, &s, &RealSys), Need::Refuse(recorder::engine::ffmpeg_args::NO_AUDIO_SOURCE.into()));
        let s = Settings { audio: AudioSource::Mic, ..Settings::default() };
        assert_eq!(resolve(RecordMode::Audio, &s, &RealSys), Need::Ready(CaptureSource::AudioOnly));
    }

    struct Sys(Option<u64>);
    impl SourceSys for Sys {
        fn area(&self, _: &AreaSel) -> Option<(u64, [u32; 4])> {
            None
        }
        fn window(&self, exe: Option<&str>) -> Option<u64> {
            exe.and(self.0)
        }
        fn device_ok(&self, _: &str) -> bool {
            false
        }
    }

    #[test]
    fn window_gone_reopens_picker() {
        let s = Settings { window_exe: Some("notepad.exe".into()), ..Settings::default() };
        assert_eq!(resolve(RecordMode::Window, &s, &Sys(Some(42))), Need::Ready(CaptureSource::Window { hwnd: 42 }));
        assert_eq!(resolve(RecordMode::Window, &s, &Sys(None)), Need::OpenPicker);
        assert_eq!(resolve(RecordMode::Window, &Settings::default(), &Sys(Some(42))), Need::OpenPicker, "never chosen");
    }

    #[test]
    fn end_note_only_when_the_window_is_gone() {
        let w = CaptureSource::Window { hwnd: 1 };
        assert_eq!(end_note(&w, false), Some(WINDOW_CLOSED));
        assert_eq!(end_note(&w, true), None);
        assert_eq!(end_note(&CaptureSource::Fullscreen, false), None);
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
