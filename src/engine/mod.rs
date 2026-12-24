pub mod ffmpeg;
pub mod ffmpeg_args;
#[cfg(any(unix, windows))]
pub mod frame_capture;
#[cfg(windows)]
pub mod native;
#[cfg(target_os = "linux")]
pub mod portal_capture;
pub mod segments;
pub mod video_input;
pub mod wgc_capture;

use crate::settings::{Codec, DevFmt, Engine, EncoderPref, Settings};
use ffmpeg_args::Encoder;
use std::path::Path;

/// Process creation flag: a spawned console program opens no window. The one definition for the whole crate and the binary
/// (`platform::process`, which also owns the non-Windows no-op).
#[cfg(windows)]
pub use crate::platform::process::CREATE_NO_WINDOW;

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
    /// The screen chosen through xdg-desktop-portal and recorded from PipeWire (Wayland).
    Portal { kind: SourceKindSetting },
}

/// What the portal picker offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SourceKindSetting {
    #[default]
    Monitor,
    Window,
}

pub const NATIVE_FULLSCREEN_ONLY: &str = "ffmpeg engine (native records Fullscreen only)"; // tr

pub const NATIVE_OWN_ENCODER: &str = "ffmpeg engine (native picks its own encoder)"; // tr

/// The engine that records `s`, plus a status note when the user's engine choice was overridden.
pub fn route(s: &Settings) -> (Engine, Option<&'static str>) {
    route_on(cfg!(windows), s)
}

/// `route` for a chosen OS family: off Windows there is no native engine, so its choice runs on ffmpeg.
fn route_on(windows: bool, s: &Settings) -> (Engine, Option<&'static str>) {
    if !windows && s.engine == Engine::Native {
        return (Engine::Ffmpeg, Some(NATIVE_FULLSCREEN_ONLY));
    }
    match s.engine {
        // native drives the Media Foundation hardware MFT itself, so a forced encoder can only be honoured by ffmpeg
        // Media Foundation's writer has no AV1 here
        Engine::Native if (s.encoder != EncoderPref::Auto || s.codec == Codec::Av1) && s.game.is_none() && s.source == CaptureSource::Fullscreen => (Engine::Ffmpeg, Some(NATIVE_OWN_ENCODER)),
        Engine::Native if s.game.is_some() || s.source != CaptureSource::Fullscreen => (Engine::Ffmpeg, Some(NATIVE_FULLSCREEN_ONLY)),
        e => (e, None),
    }
}

/// On a Wayland session the screen cannot be grabbed by ffmpeg: a Fullscreen recording goes through the portal. `None`
/// when `s` is recorded as it is.
pub(crate) fn portal_settings(s: &Settings, wayland: bool) -> Option<Settings> {
    (wayland && s.source == CaptureSource::Fullscreen && s.game.is_none()).then(|| Settings { source: CaptureSource::Portal { kind: SourceKindSetting::Monitor }, ..s.clone() })
}

pub const ENCODER_FALLBACK: &str = "Chosen encoder unavailable; using automatic choice"; // tr

pub fn encoder_order(p: EncoderPref) -> &'static [Encoder] {
    match p {
        #[cfg(windows)]
        EncoderPref::Auto => &[Encoder::Nvenc, Encoder::Amf, Encoder::Qsv, Encoder::Software],
        // NVIDIA first (this is also what the proprietary driver users want), then Intel/AMD through VA-API
        #[cfg(target_os = "linux")]
        EncoderPref::Auto => &[Encoder::Nvenc, Encoder::Vaapi, Encoder::Software],
        #[cfg(target_os = "macos")]
        EncoderPref::Auto => &[Encoder::Videotoolbox, Encoder::Software],
        #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
        EncoderPref::Auto => &[Encoder::Software],
        EncoderPref::Nvenc => &[Encoder::Nvenc],
        EncoderPref::Amf => &[Encoder::Amf],
        EncoderPref::Vaapi => &[Encoder::Vaapi],
        EncoderPref::Videotoolbox => &[Encoder::Videotoolbox],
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
    /// Set once ffmpeg reports it is behind real time; read after `stop`.
    fn lag_flag(&self) -> Option<std::sync::Arc<std::sync::atomic::AtomicBool>> {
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
    let routed;
    let s = match portal_settings(s, video_input::wayland_session()) {
        Some(p) => {
            routed = p;
            &routed
        }
        None => s,
    };
    // a game, window, area, device or audio-only recording needs the ffmpeg engine
    let (engine, note) = route(s);
    let r = match engine {
        Engine::Ffmpeg if matches!(s.source, CaptureSource::Portal { .. }) => start_portal(s, out, note),
        #[cfg(target_os = "macos")]
        Engine::Ffmpeg if matches!(s.source, CaptureSource::Fullscreen | CaptureSource::Area { .. } | CaptureSource::Window { .. }) && s.game.is_none() => start_screen(s, out, note),
        // no Direct3D capture in ffmpeg: our own window capture, and GDI (with its note) if that cannot start either
        #[cfg(windows)]
        Engine::Ffmpeg if wgc_capture::own_capture_window(s, &|| ffmpeg::d3d11_capture_works(ffmpeg::ffmpeg_program())).is_some() => {
            start_frames(s, out, note, |s| wgc_capture::window_source(s)).or_else(|e| {
                eprintln!("window capture: {e}; using GDI");
                start_ffmpeg(s, out, note)
            })
        }
        Engine::Ffmpeg => start_ffmpeg(s, out, note),
        #[cfg(windows)]
        Engine::Native => native::start_native(s, out).map(|r| Box::new(r) as Box<dyn Recorder>),
        // `route` never returns Native here; the arm only keeps the match exhaustive
        #[cfg(not(windows))]
        Engine::Native => Err(video_input::NO_CAPTURE_BACKEND.to_string()),
    };
    if r.is_err() {
        // A failed start must not leave a junk (empty or header-only) file behind.
        let _ = std::fs::remove_file(out);
    }
    r
}

fn start_ffmpeg(s: &Settings, out: &Path, note: Option<&'static str>) -> Result<Box<dyn Recorder>, String> {
    ffmpeg::start(s, out).map(|mut r| {
        r.add_note(note);
        let s2 = s.clone();
        let next: segments::StartPart = Box::new(move |p| ffmpeg::start(&s2, p).map(|r| Box::new(r) as Box<dyn Recorder>));
        Box::new(segments::Segmented::new(Box::new(r), out, next, Box::new(ffmpeg::concat))) as Box<dyn Recorder>
    })
}

/// The Wayland screen: encoder first (a missing ffmpeg must not cost the user a picker), then the portal, then ffmpeg.
#[cfg(target_os = "linux")]
fn start_portal(s: &Settings, out: &Path, note: Option<&'static str>) -> Result<Box<dyn Recorder>, String> {
    let CaptureSource::Portal { kind } = s.source else { return Err(video_input::NO_CAPTURE_BACKEND.into()) };
    start_frames(s, out, note, |_| portal_capture::portal_source(kind))
}

/// The Mac's screen, an area of it or one window, through ScreenCaptureKit.
#[cfg(target_os = "macos")]
fn start_screen(s: &Settings, out: &Path, note: Option<&'static str>) -> Result<Box<dyn Recorder>, String> {
    start_frames(s, out, note, |s| crate::platform::macos::sck::screen_source(&s.source, s.fps))
}

/// A recording of pictures the app delivers itself: the encoder is chosen, then `open` gets the source, then ffmpeg.
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
fn start_frames(s: &Settings, out: &Path, note: Option<&'static str>, open: impl FnOnce(&Settings) -> Result<frame_capture::FrameCapture, String>) -> Result<Box<dyn Recorder>, String> {
    let (mut s, enc, enc_note) = ffmpeg::choose_encoder(s)?;
    let slow = ffmpeg::tune_software(&mut s, enc);
    let cap = open(&s)?;
    s.capture_size = Some(cap.size);
    let rate = ffmpeg::fit_rate(ffmpeg::ffmpeg_program(), &mut s, enc, Some(cap.size));
    let mut r = frame_capture::start_with(ffmpeg::ffmpeg_program(), enc, &s, out, cap)?;
    r.add_note(enc_note.as_deref());
    r.add_note(slow);
    r.add_note(rate);
    r.add_note(note);
    Ok(Box::new(r))
}

#[cfg(not(target_os = "linux"))]
fn start_portal(_s: &Settings, _out: &Path, _note: Option<&'static str>) -> Result<Box<dyn Recorder>, String> {
    Err(video_input::NO_CAPTURE_BACKEND.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::GameCapture;

    #[test]
    fn encoder_order_table() {
        use ffmpeg_args::Encoder::*;
        #[cfg(windows)]
        assert_eq!(encoder_order(EncoderPref::Auto), [Nvenc, Amf, Qsv, Software]);
        #[cfg(target_os = "linux")]
        assert_eq!(encoder_order(EncoderPref::Auto), [Nvenc, Vaapi, Software]);
        #[cfg(target_os = "macos")]
        assert_eq!(encoder_order(EncoderPref::Auto), [Videotoolbox, Software]);
        assert_eq!(encoder_order(EncoderPref::Vaapi), [Vaapi]);
        assert_eq!(encoder_order(EncoderPref::Videotoolbox), [Videotoolbox]);
        assert_eq!(encoder_order(EncoderPref::Nvenc), [Nvenc]);
        assert_eq!(encoder_order(EncoderPref::Amf), [Amf]);
        assert_eq!(encoder_order(EncoderPref::Software), [Software]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn encoder_order_linux_is_nvenc_vaapi_software() {
        use ffmpeg_args::Encoder::*;
        assert_eq!(encoder_order(EncoderPref::Auto), [Nvenc, Vaapi, Software]);
        assert_eq!(choose(EncoderPref::Auto, &|e| e == Vaapi), (Vaapi, None), "no NVIDIA card: VA-API is next");
        assert_eq!(choose(EncoderPref::Auto, &|_| true), (Nvenc, None));
        assert_eq!(choose(EncoderPref::Auto, &|_| false), (Software, None));
        assert_eq!(choose(EncoderPref::Vaapi, &|e| e == Vaapi), (Vaapi, None));
        assert_eq!(choose(EncoderPref::Vaapi, &|_| false), (Software, Some(ENCODER_FALLBACK)), "a forced VA-API that fails falls back to Auto");
        assert!(!encoder_order(EncoderPref::Auto).contains(&Amf), "no AMF encoder on Linux");
    }

    #[test]
    fn forced_unavailable_falls_back_with_notice() {
        use ffmpeg_args::Encoder::*;
        #[cfg(windows)]
        assert_eq!(choose(EncoderPref::Nvenc, &|e| e != Nvenc), (Amf, Some(ENCODER_FALLBACK)));
        #[cfg(not(windows))]
        assert_eq!(
            choose(EncoderPref::Nvenc, &|e| e != Nvenc),
            (if cfg!(target_os = "linux") { Vaapi } else if cfg!(target_os = "macos") { Videotoolbox } else { Software }, Some(ENCODER_FALLBACK)),
        );
        assert_eq!(choose(EncoderPref::Nvenc, &|e| e == Software), (Software, Some(ENCODER_FALLBACK)));
        assert_eq!(choose(EncoderPref::Amf, &|e| e == Amf), (Amf, None));
    }

    #[test]
    fn auto_has_no_notice() {
        use ffmpeg_args::Encoder::*;
        #[cfg(windows)]
        assert_eq!(choose(EncoderPref::Auto, &|e| e == Amf), (Amf, None));
        #[cfg(not(windows))]
        assert_eq!(choose(EncoderPref::Auto, &|e| e == Amf), (Software, None)); // no AMF off Windows
        assert_eq!(choose(EncoderPref::Auto, &|_| false), (Software, None));
        assert_eq!(choose(EncoderPref::Software, &|_| panic!("software is never probed")), (Software, None));
    }

    #[cfg(windows)]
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

    #[cfg(windows)]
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

    #[test]
    fn fullscreen_on_wayland_records_through_the_portal() {
        let s = Settings::default();
        let p = portal_settings(&s, true).expect("a Wayland screen recording needs the portal");
        assert_eq!(p.source, CaptureSource::Portal { kind: SourceKindSetting::Monitor });
        assert_eq!(portal_settings(&s, false), None, "X11 and the other systems record as before");
        let area = Settings { source: CaptureSource::Area { hmonitor: 1, crop: [0; 4] }, ..Settings::default() };
        assert_eq!(portal_settings(&area, true), None, "only the whole screen is the portal's job");
        let audio = Settings { source: CaptureSource::AudioOnly, ..Settings::default() };
        assert_eq!(portal_settings(&audio, true), None, "audio-only never asks for a screen");
        let game = Settings { game: Some(GameCapture { hwnd: 1, window: true, monitor_idx: 0, out_size: None }), ..Settings::default() };
        assert_eq!(portal_settings(&game, true), None);
    }

    #[test]
    fn a_portal_source_never_routes_to_the_native_engine() {
        let s = Settings { engine: Engine::Native, source: CaptureSource::Portal { kind: SourceKindSetting::Monitor }, ..Settings::default() };
        assert_eq!(route_on(true, &s).0, Engine::Ffmpeg);
        assert_eq!(route_on(false, &s).0, Engine::Ffmpeg);
    }

    #[test]
    fn route_on_linux_never_picks_native() {
        let native = |encoder, source, game| Settings { engine: Engine::Native, encoder, source, game, ..Settings::default() };
        let g = GameCapture { hwnd: 1, window: true, monitor_idx: 0, out_size: None };
        for encoder in [EncoderPref::Auto, EncoderPref::Nvenc, EncoderPref::Amf, EncoderPref::Software] {
            for source in [CaptureSource::Fullscreen, CaptureSource::AudioOnly, CaptureSource::Window { hwnd: 2 }] {
                for game in [None, Some(g)] {
                    let s = native(encoder, source.clone(), game);
                    assert_eq!(route_on(false, &s), (Engine::Ffmpeg, Some(NATIVE_FULLSCREEN_ONLY)), "{encoder:?} {source:?} {game:?}");
                }
            }
        }
        // a plain ffmpeg choice is untouched, and Windows keeps its table
        assert_eq!(route_on(false, &Settings::default()), (Engine::Ffmpeg, None));
        assert_eq!(route_on(true, &native(EncoderPref::Auto, CaptureSource::Fullscreen, None)), (Engine::Native, None));
        assert_eq!(route_on(true, &native(EncoderPref::Nvenc, CaptureSource::Fullscreen, None)), (Engine::Ffmpeg, Some(NATIVE_OWN_ENCODER)));
        assert_eq!(route_on(true, &native(EncoderPref::Auto, CaptureSource::AudioOnly, None)), (Engine::Ffmpeg, Some(NATIVE_FULLSCREEN_ONLY)));
        if !cfg!(windows) {
            assert_eq!(route(&native(EncoderPref::Auto, CaptureSource::Fullscreen, None)).0, Engine::Ffmpeg);
        }
    }
}
