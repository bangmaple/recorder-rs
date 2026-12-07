//! The Windows capture inputs (ddagrab, gfxcapture, dshow) as pure string builders, moved verbatim from
//! `ffmpeg_args`. They compile on every OS so their argv tests run everywhere; `video_input::for_source` only
//! selects them on Windows.
use crate::engine::ffmpeg_args::{dshow_input, InputCaps, NO_GFX_AREA, NO_GFX_WINDOW};
use crate::engine::CaptureSource;
use crate::settings::GameCapture;

fn even(x: u32) -> u32 {
    x & !1
}

fn lavfi(graph: String) -> Result<Vec<String>, String> {
    Ok(vec!["-f".into(), "lavfi".into(), "-i".into(), graph])
}

/// The input part of the argv for one capture source (no output options). Only integers and validated names enter.
pub fn input_args(src: &CaptureSource, fps: u32, caps: &InputCaps) -> Result<Vec<String>, String> {
    match src {
        CaptureSource::Fullscreen => lavfi(format!("ddagrab=output_idx=0:framerate={fps}")),
        CaptureSource::Area { hmonitor, crop: [l, t, r, b] } => {
            if !caps.gfxcapture {
                return Err(NO_GFX_AREA.into());
            }
            lavfi(format!("gfxcapture=hmonitor={hmonitor}:crop_left={l}:crop_top={t}:crop_right={r}:crop_bottom={b}:max_framerate={fps}:capture_cursor=1,fps={fps}"))
        }
        CaptureSource::Window { hwnd } => {
            if caps.gfxcapture {
                return lavfi(format!("gfxcapture=hwnd={hwnd}:max_framerate={fps}:capture_cursor=1,fps={fps}"));
            }
            // ddagrab output indices do not map reliably to monitors across adapters: only the primary one is safe
            let Some((x, y, w, h)) = caps.window_on_primary else { return Err(NO_GFX_WINDOW.into()) };
            lavfi(format!("ddagrab=output_idx=0:framerate={fps}:offset_x={}:offset_y={}:video_size={}x{}", x.max(0), y.max(0), even(w), even(h)))
        }
        CaptureSource::Device { video, audio, fmt } => {
            let mut a: Vec<String> = ["-f", "dshow", "-rtbufsize", "512M", "-thread_queue_size", "1024"].map(String::from).to_vec();
            if let Some(f) = fmt {
                a.extend(["-video_size".into(), format!("{}x{}", f.w, f.h), "-framerate".into(), f.fps.to_string()]);
                if f.codec == "mjpeg" {
                    a.extend(["-vcodec".into(), "mjpeg".into()]);
                }
            }
            a.extend(["-i".into(), dshow_input(video, audio.as_deref())?]);
            Ok(a)
        }
        CaptureSource::AudioOnly => Ok(["-f", "f32le", "-ar", "48000", "-ac", "2", "-i", "pipe:0"].map(String::from).to_vec()),
        // frames come through the raw pipe (`video_input::pipe`), never through an ffmpeg capture device
        CaptureSource::Portal { .. } => Err(super::NO_CAPTURE_BACKEND.into()),
    }
}

/// A game: its window by gfxcapture (scaled above 1080p), else the shared window fallback (primary monitor only).
pub fn game(g: &GameCapture, fps: u32, caps: &InputCaps) -> Result<Vec<String>, String> {
    if !g.window {
        return input_args(&CaptureSource::Window { hwnd: g.hwnd as u64 }, fps, &InputCaps { gfxcapture: false, ..*caps });
    }
    let size = g.out_size.map(|(w, h)| format!(":width={w}:height={h}:resize_mode=scale_aspect")).unwrap_or_default();
    lavfi(format!("gfxcapture=hwnd={}:max_framerate={fps}{size},fps={fps}", g.hwnd))
}
