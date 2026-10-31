pub mod ffmpeg;
pub mod ffmpeg_args;
pub mod native;
pub mod segments;

use crate::settings::{DevFmt, Engine, EncoderPref, Settings};
use ffmpeg_args::Encoder;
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

pub const NATIVE_OWN_ENCODER: &str = "ffmpeg engine (native picks its own encoder)"; // tr

/// The engine that records `s`, plus a status note when the user's engine choice was overridden.
pub fn route(s: &Settings) -> (Engine, Option<&'static str>) {
    match s.engine {
        // native drives the Media Foundation hardware MFT itself, so a forced encoder can only be honoured by ffmpeg
        Engine::Native if s.encoder != EncoderPref::Auto && s.game.is_none() && s.source == CaptureSource::Fullscreen => (Engine::Ffmpeg, Some(NATIVE_OWN_ENCODER)),
        Engine::Native if s.game.is_some() || s.source != CaptureSource::Fullscreen => (Engine::Ffmpeg, Some(NATIVE_FULLSCREEN_ONLY)),
        e => (e, None),
    }
}

pub const ENCODER_FALLBACK: &str = "Chosen encoder unavailable; using automatic choice"; // tr

pub fn encoder_order(p: EncoderPref) -> &'static [Encoder] {
    match p {
        EncoderPref::Auto => &[Encoder::Nvenc, Encoder::Amf, Encoder::Software],
        EncoderPref::Nvenc => &[Encoder::Nvenc],
        EncoderPref::Amf => &[Encoder::Amf],
        EncoderPref::Software => &[Encoder::Software],
    }
}

/// The encoder for `p`; a forced hardware encoder whose probe fails falls back to Auto order with a notice.
pub fn choose(p: EncoderPref, probe: &dyn Fn(Encoder) -> bool) -> (Encoder, Option<&'static str>) {
    let auto = || encoder_order(EncoderPref::Auto).iter().copied().find(|e| *e == Encoder::Software || probe(*e)).unwrap_or(Encoder::Software);
    match (p, encoder_order(p)[0]) {
        (EncoderPref::Auto, _) => (auto(), None),
        (_, f) if f == Encoder::Software || probe(f) => (f, None),
        _ => (auto(), Some(ENCODER_FALLBACK)),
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
    /// Filled at stop with a note the user must see although the recording saved (a join that failed).
    fn warning_slot(&self) -> Option<Warning> {
        None
    }
    fn pause(&mut self) -> Result<(), String> {
        Err(CANNOT_PAUSE.into())
    }
    fn resume(&mut self) -> Result<(), String> {
        Err(CANNOT_PAUSE.into())
    }
}

pub type Warning = std::sync::Arc<std::sync::Mutex<Option<String>>>;

pub const CANNOT_PAUSE: &str = "This recording cannot be paused"; // tr

pub fn start(s: &Settings, out: &Path) -> Result<Box<dyn Recorder>, String> {
    // a game, window, area, device or audio-only recording needs the ffmpeg engine
    let (engine, note) = route(s);
    let r = match engine {
        Engine::Ffmpeg => ffmpeg::start(s, out).map(|mut r| {
            r.add_note(note);
            let s2 = s.clone();
            let next: segments::StartPart = Box::new(move |p| ffmpeg::start(&s2, p).map(|r| Box::new(r) as Box<dyn Recorder>));
            Box::new(segments::Segmented::new(Box::new(r), out, next, Box::new(ffmpeg::concat))) as Box<dyn Recorder>
        }),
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
    fn encoder_order_table() {
        use ffmpeg_args::Encoder::*;
        assert_eq!(encoder_order(EncoderPref::Auto), [Nvenc, Amf, Software]);
        assert_eq!(encoder_order(EncoderPref::Nvenc), [Nvenc]);
        assert_eq!(encoder_order(EncoderPref::Amf), [Amf]);
        assert_eq!(encoder_order(EncoderPref::Software), [Software]);
    }

    #[test]
    fn forced_unavailable_falls_back_with_notice() {
        use ffmpeg_args::Encoder::*;
        assert_eq!(choose(EncoderPref::Nvenc, &|e| e != Nvenc), (Amf, Some(ENCODER_FALLBACK)));
        assert_eq!(choose(EncoderPref::Nvenc, &|e| e == Software), (Software, Some(ENCODER_FALLBACK)));
        assert_eq!(choose(EncoderPref::Amf, &|e| e == Amf), (Amf, None));
    }

    #[test]
    fn auto_has_no_notice() {
        use ffmpeg_args::Encoder::*;
        assert_eq!(choose(EncoderPref::Auto, &|e| e == Amf), (Amf, None));
        assert_eq!(choose(EncoderPref::Auto, &|_| false), (Software, None));
        assert_eq!(choose(EncoderPref::Software, &|_| panic!("software is never probed")), (Software, None));
    }

    #[test]
    fn native_with_a_forced_encoder_routes_to_ffmpeg_with_a_note() {
        let native = |encoder| Settings { engine: Engine::Native, encoder, ..Settings::default() };
        assert_eq!(route(&native(EncoderPref::Auto)), (Engine::Native, None));
        for p in [EncoderPref::Nvenc, EncoderPref::Amf, EncoderPref::Software] {
            assert_eq!(route(&native(p)), (Engine::Ffmpeg, Some(NATIVE_OWN_ENCODER)), "{p:?}");
        }
        let ffmpeg = Settings { encoder: EncoderPref::Nvenc, ..Settings::default() };
        assert_eq!(route(&ffmpeg), (Engine::Ffmpeg, None));
    }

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
