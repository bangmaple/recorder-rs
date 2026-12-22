//! The desktop side of `recorder::app::source`: the real system facts, the start note and the test stand-in.

use recorder::capture::windows::WINDOW_BLOCKS;
use recorder::engine::CaptureSource;
use recorder::settings::AreaSel;

pub use recorder::app::source::{apply_origin_rules, audio_note, end_note, resolve, with_dropped, Need, SourceSys};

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

#[cfg(test)]
mod tests {
    use super::*;
    use recorder::settings::{AudioSource, RecordMode, Settings};

    #[test]
    fn refuses_without_any_sound_source() {
        let s = Settings { audio: AudioSource::None, ..Settings::default() };
        assert_eq!(resolve(RecordMode::Audio, &s, &RealSys), Need::Refuse(recorder::engine::ffmpeg_args::NO_AUDIO_SOURCE.into()));
        let s = Settings { audio: AudioSource::Mic, ..Settings::default() };
        assert_eq!(resolve(RecordMode::Audio, &s, &RealSys), Need::Ready(CaptureSource::AudioOnly));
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
    fn invalid_saved_audio_is_reported() {
        let s = Settings { record_mode: RecordMode::Device, device_video: Some("@v".into()), device_audio: Some("bad:a".into()), ..Settings::default() };
        assert!(audio_note(&s, &RealSys).is_some());
        assert!(audio_note(&Settings { device_audio: Some("@a".into()), ..s }, &RealSys).is_none());
    }
}
