pub mod ffmpeg;
pub mod ffmpeg_args;
pub mod native;

use crate::settings::{DevFmt, Engine, Settings};
use std::path::Path;

/// Process creation flag: a spawned console program opens no window. The one definition for the whole crate and the binary.
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// What one recording captures. Set on the per-recording `Settings` clone (never saved), like `loopback_pid`.
#[derive(Clone, Debug, PartialEq, Default)]
pub enum CaptureSource {
    #[default]
    Fullscreen,
    /// gfxcapture of one monitor; `crop` = left, top, right, bottom in physical px.
    Area { hmonitor: u64, crop: [u32; 4] },
    Window { hwnd: u64 },
    /// dshow alternative names; validated by `ffmpeg_args::dshow_input`.
    Device { video: String, audio: Option<String>, fmt: Option<DevFmt> },
    AudioOnly,
}

pub const NATIVE_FULLSCREEN_ONLY: &str = "ffmpeg engine (native records Fullscreen only)"; // tr

/// The engine that records `s`, plus a status note when the user's engine choice was overridden.
pub fn route(s: &Settings) -> (Engine, Option<&'static str>) {
    match s.engine {
        Engine::Native if s.game.is_some() || s.source != CaptureSource::Fullscreen => (Engine::Ffmpeg, Some(NATIVE_FULLSCREEN_ONLY)),
        e => (e, None),
    }
}

pub trait Recorder: Send {
    fn stop(self: Box<Self>) -> Result<(), String>;
    /// False once capture has ended on its own (ffmpeg exited, native worker finished); `stop` then reports why.
    fn alive(&self) -> bool;
    /// One-line description of what is recording (engine, encoder, fps, caveats) for the status line.
    fn info(&self) -> String;
    /// Set once the engine saw "real-time buffer too full" (device frames dropped); read after `stop`.
    fn dropped_flag(&self) -> Option<std::sync::Arc<std::sync::atomic::AtomicBool>> {
        None
    }
}

pub fn start(s: &Settings, out: &Path) -> Result<Box<dyn Recorder>, String> {
    // a game, window, area, device or audio-only recording needs the ffmpeg engine
    let r = match route(s).0 {
        Engine::Ffmpeg => ffmpeg::start(s, out).map(|r| Box::new(r) as Box<dyn Recorder>),
        Engine::Native => native::start_native(s, out).map(|r| Box::new(r) as Box<dyn Recorder>),
    };
    if r.is_err() {
        // A failed start must not leave a junk (empty or header-only) file behind.
        let _ = std::fs::remove_file(out);
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::GameCapture;

    #[test]
    fn native_routes_non_fullscreen_to_ffmpeg() {
        let native = |source| Settings { engine: Engine::Native, source, ..Settings::default() };
        assert_eq!(route(&native(CaptureSource::Fullscreen)), (Engine::Native, None));
        assert_eq!(route(&Settings::default()), (Engine::Ffmpeg, None));
        for src in [
            CaptureSource::Area { hmonitor: 1, crop: [0; 4] },
            CaptureSource::Window { hwnd: 2 },
            CaptureSource::Device { video: "@v".into(), audio: None, fmt: None },
            CaptureSource::AudioOnly,
        ] {
            assert_eq!(route(&native(src.clone())), (Engine::Ffmpeg, Some(NATIVE_FULLSCREEN_ONLY)), "{src:?}");
        }
        let g = Settings { game: Some(GameCapture { hwnd: 1, window: true, monitor_idx: 0, out_size: None }), ..native(CaptureSource::Fullscreen) };
        assert_eq!(route(&g).0, Engine::Ffmpeg);
    }
}
