use super::CaptureSource;
use crate::settings::{AudioSource, Codec, GameCapture, Quality, Settings};
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Encoder {
    Nvenc,
    Amf,
    Software,
}

pub fn quality_value(codec: Codec, q: Quality) -> u32 {
    let hevc = match q {
        Quality::Small => 32,
        Quality::Balanced => 28,
        Quality::High => 23,
    };
    match codec {
        Codec::Hevc => hevc,
        Codec::H264 => hevc - 3,
    }
}

pub fn encoder_name(codec: Codec, enc: Encoder) -> &'static str {
    match (codec, enc) {
        (Codec::Hevc, Encoder::Nvenc) => "hevc_nvenc",
        (Codec::H264, Encoder::Nvenc) => "h264_nvenc",
        (Codec::Hevc, Encoder::Amf) => "hevc_amf",
        (Codec::H264, Encoder::Amf) => "h264_amf",
        (Codec::Hevc, Encoder::Software) => "libx265",
        (Codec::H264, Encoder::Software) => "libx264",
    }
}

/// Per-encoder video codec tail shared by recording and editor export.
pub fn video_codec_args(codec: Codec, quality: Quality, enc: Encoder) -> Vec<String> {
    let qv = quality_value(codec, quality).to_string();
    let tail: &[&str] = match enc {
        Encoder::Nvenc => &["-rc", "vbr", "-cq", &qv, "-b:v", "0"],
        Encoder::Amf => &["-rc", "cqp", "-qp_i", &qv, "-qp_p", &qv],
        Encoder::Software => &["-crf", &qv, "-pix_fmt", "yuv420p"],
    };
    ["-c:v", encoder_name(codec, enc)]
        .iter()
        .chain(tail)
        .map(|x| x.to_string())
        .collect()
}

/// Game presets favour a low load on the game: the fastest encoder preset.
pub fn game_codec_tail(enc: Encoder) -> &'static [&'static str] {
    match enc {
        Encoder::Nvenc => &["-preset", "p1"],
        Encoder::Amf => &["-quality", "speed"],
        Encoder::Software => &["-preset", "ultrafast"],
    }
}

pub const NO_GFX_AREA: &str = "This ffmpeg build cannot record an area; update ffmpeg (9.0 or newer)"; // tr
pub const NO_GFX_WINDOW: &str = "This ffmpeg build cannot record a single window; update ffmpeg"; // tr
pub const NO_AUDIO_SOURCE: &str = "Turn on system sound or the microphone to record audio"; // tr
const MAX_DSHOW_NAME: usize = 512;

/// What this ffmpeg and desktop can capture. `window_on_primary`: the window rect (x, y, w, h) relative to the primary
/// monitor when the window is on it, None otherwise; only used when gfxcapture is missing.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct InputCaps {
    pub gfxcapture: bool,
    pub window_on_primary: Option<(i32, i32, u32, u32)>,
}

/// The dshow `-i` value. A `:` separates video from audio and has no escape, so names holding one are refused;
/// the value is one argv element (no shell), and quotes or control characters never reach ffmpeg.
pub fn dshow_input(video: &str, audio: Option<&str>) -> Result<String, String> {
    let check = |n: &str| {
        if n.is_empty() || n.len() > MAX_DSHOW_NAME || n.chars().any(|c| c == '"' || c == ':' || c.is_control()) {
            Err(format!("unusable capture device name ({} bytes)", n.len()))
        } else {
            Ok(())
        }
    };
    check(video)?;
    let mut v = format!("video={video}");
    if let Some(a) = audio {
        check(a)?;
        v.push_str(&format!(":audio={a}"));
    }
    Ok(v)
}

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
    }
}

/// A game: its window by gfxcapture (scaled above 1080p), else the shared window fallback (primary monitor only).
fn game_input(g: &GameCapture, fps: u32, caps: &InputCaps) -> Result<Vec<String>, String> {
    if !g.window {
        return input_args(&CaptureSource::Window { hwnd: g.hwnd as u64 }, fps, &InputCaps { gfxcapture: false, ..*caps });
    }
    let size = g.out_size.map(|(w, h)| format!(":width={w}:height={h}:resize_mode=scale_aspect")).unwrap_or_default();
    lavfi(format!("gfxcapture=hwnd={}:max_framerate={fps}{size},fps={fps}", g.hwnd))
}

const FRAG: [&str; 4] = ["-frag_duration", "1000000", "-movflags", "+frag_keyframe+empty_moov+default_base_moof"];

pub fn build_args(s: &Settings, enc: Encoder, with_audio: bool, out: &Path, caps: &InputCaps) -> Result<Vec<String>, String> {
    let out = out.to_string_lossy().into_owned();
    let mut a: Vec<String> = vec!["-y".into()];
    if s.source == CaptureSource::AudioOnly {
        if s.audio == AudioSource::None {
            return Err(NO_AUDIO_SOURCE.into());
        }
        a.extend(input_args(&CaptureSource::AudioOnly, s.fps, caps)?);
        a.extend(["-c:a", "aac", "-b:a", "192k"].map(String::from));
        a.extend(FRAG.map(String::from));
        a.extend(["-f".into(), "mp4".into(), out]);
        return Ok(a);
    }
    let device = matches!(s.source, CaptureSource::Device { .. });
    let device_audio = matches!(&s.source, CaptureSource::Device { audio: Some(_), .. });
    a.extend(match &s.game {
        Some(g) => game_input(g, s.fps.min(60), caps)?,
        None => input_args(&s.source, s.fps, caps)?,
    });
    // a dshow device that has audio brings its own sound in the same input: no pipe then; one without gets the user's sound piped
    let pipe = with_audio && !device_audio;
    if pipe {
        // a game stalls the machine in bursts: a deeper audio queue keeps the pipe from backing up into the capture
        if s.game.is_some() {
            a.extend(["-thread_queue_size", "1024"].map(String::from));
        }
        a.extend(input_args(&CaptureSource::AudioOnly, s.fps, caps)?);
    }
    a.extend(["-map", "0:v"].map(String::from));
    if pipe {
        a.extend(["-map", "1:a"].map(String::from));
    } else if device_audio {
        a.extend(["-map", "0:a"].map(String::from));
    }
    // a window that is minimised or hidden delivers no frames: repeat the last one so video keeps the audio's length
    if s.game.is_some_and(|g| g.window) {
        a.extend(["-fps_mode", "cfr"].map(String::from));
    }
    if device {
        // RGB/YUYV device frames -> 4:2:0, which every player decodes
        a.extend(["-vf", "format=yuv420p"].map(String::from));
    } else if enc == Encoder::Software {
        // ddagrab and gfxcapture yield D3D11 frames; the software encoder needs them in system memory.
        a.extend(["-vf", "hwdownload,format=bgra"].map(String::from));
    }
    a.extend(video_codec_args(s.codec, s.quality, enc));
    if s.game.is_some() {
        a.extend(game_codec_tail(enc).iter().map(|x| x.to_string()));
    }
    // h264_nvenc emits B-frames by default; with an audio pipe attached that stalls the whole pipeline (4 s recording -> 0.8 s).
    a.extend(["-bf", "0"].map(String::from));
    if pipe || device_audio {
        a.extend(["-c:a", "aac", "-b:a", "160k"].map(String::from));
    }
    if pipe {
        a.push("-shortest".into());
    }
    a.extend(FRAG.map(String::from));
    a.push(out);
    Ok(a)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::DevFmt;

    const GFX: InputCaps = InputCaps { gfxcapture: true, window_on_primary: None };

    fn ba(s: &Settings, enc: Encoder, audio: bool) -> Vec<String> {
        build_args(s, enc, audio, Path::new("out.mp4"), &GFX).unwrap()
    }

    fn inp(src: CaptureSource, caps: InputCaps) -> Result<String, String> {
        input_args(&src, 60, &caps).map(|a| a.join(" "))
    }

    // Parts must appear in this order; each part is a contiguous run of whole tokens.
    fn in_order(args: &[String], parts: &[&str]) -> bool {
        let hay = format!(" {} ", args.join(" "));
        let mut from = 0;
        for p in parts {
            match hay[from..].find(&format!(" {p} ")) {
                Some(i) => from += i + p.len() + 1,
                None => return false,
            }
        }
        true
    }

    #[test]
    fn quality_and_encoder_tables() {
        assert_eq!(quality_value(Codec::Hevc, Quality::Small), 32);
        assert_eq!(quality_value(Codec::Hevc, Quality::Balanced), 28);
        assert_eq!(quality_value(Codec::Hevc, Quality::High), 23);
        assert_eq!(quality_value(Codec::H264, Quality::Small), 29);
        assert_eq!(quality_value(Codec::H264, Quality::Balanced), 25);
        assert_eq!(quality_value(Codec::H264, Quality::High), 20);
        assert_eq!(encoder_name(Codec::Hevc, Encoder::Nvenc), "hevc_nvenc");
        assert_eq!(encoder_name(Codec::H264, Encoder::Nvenc), "h264_nvenc");
        assert_eq!(encoder_name(Codec::Hevc, Encoder::Amf), "hevc_amf");
        assert_eq!(encoder_name(Codec::H264, Encoder::Amf), "h264_amf");
        assert_eq!(encoder_name(Codec::Hevc, Encoder::Software), "libx265");
        assert_eq!(encoder_name(Codec::H264, Encoder::Software), "libx264");
    }

    #[test]
    fn nvenc_hevc_balanced_60_with_audio() {
        let s = Settings::default();
        let a = ba(&s, Encoder::Nvenc, true);
        assert_eq!(a[0], "-y");
        assert!(in_order(
            &a,
            &[
                "-f lavfi -i ddagrab=output_idx=0:framerate=60",
                "-f f32le -ar 48000 -ac 2 -i pipe:0",
                "-map 0:v -map 1:a",
                "-c:v hevc_nvenc -rc vbr -cq 28 -b:v 0",
                "-bf 0",
                "-c:a aac -b:a 160k",
                "-shortest",
                "-frag_duration 1000000 -movflags +frag_keyframe+empty_moov+default_base_moof",
                "out.mp4",
            ]
        ), "{a:?}");
        assert!(!a.iter().any(|x| x == "-vf" || x == "-pix_fmt"), "{a:?}");
    }

    #[test]
    fn software_h264_uses_hwdownload_and_crf() {
        let s = Settings { codec: Codec::H264, ..Settings::default() };
        let a = ba(&s, Encoder::Software, true);
        assert!(in_order(&a, &["-vf hwdownload,format=bgra", "-c:v libx264", "-crf 25", "-pix_fmt yuv420p"]), "{a:?}");
    }

    #[test]
    fn amf_uses_qp() {
        let s = Settings::default();
        let a = ba(&s, Encoder::Amf, true);
        assert!(in_order(&a, &["-c:v hevc_amf -rc cqp -qp_i 28 -qp_p 28"]), "{a:?}");
    }

    fn game(window: bool, out_size: Option<(u32, u32)>) -> Settings {
        Settings { codec: Codec::H264, game: Some(GameCapture { hwnd: 4242, window, monitor_idx: 1, out_size }), ..Settings::default() }
    }

    #[test]
    fn game_gfxcapture_nvenc_h264_p1() {
        let a = ba(&game(true, None), Encoder::Nvenc, true);
        assert!(in_order(
            &a,
            &[
                "-f lavfi -i gfxcapture=hwnd=4242:max_framerate=60,fps=60",
                "-f f32le -ar 48000 -ac 2 -i pipe:0",
                "-map 0:v -map 1:a",
                "-fps_mode cfr",
                "-c:v h264_nvenc -rc vbr -cq 25 -b:v 0",
                "-preset p1",
                "-bf 0",
            ]
        ), "{a:?}");
        assert!(!a.iter().any(|x| x == "-tune" || x == "-delay" || x == "-rc-lookahead" || x.contains("ddagrab")), "{a:?}");
    }

    #[test]
    fn game_audio_input_has_a_deep_queue_and_other_recordings_are_unchanged() {
        let a = ba(&game(true, None), Encoder::Nvenc, true);
        assert!(in_order(&a, &["-thread_queue_size 1024 -f f32le -ar 48000 -ac 2 -i pipe:0"]), "{a:?}");
        let plain = ba(&Settings::default(), Encoder::Nvenc, true);
        assert!(!plain.iter().any(|x| x == "-thread_queue_size"), "{plain:?}");
    }

    #[test]
    fn game_gfxcapture_scaled_above_1080p() {
        let a = ba(&game(true, Some((1920, 1080))), Encoder::Nvenc, true);
        assert!(in_order(&a, &["-f lavfi -i gfxcapture=hwnd=4242:max_framerate=60:width=1920:height=1080:resize_mode=scale_aspect,fps=60"]), "{a:?}");
    }

    #[test]
    fn game_fps_capped_at_60() {
        let a = ba(&Settings { fps: 120, ..game(true, None) }, Encoder::Nvenc, true);
        assert!(in_order(&a, &["-f lavfi -i gfxcapture=hwnd=4242:max_framerate=60,fps=60"]), "{a:?}");
    }

    /// The games' pinned strings stay; only the ddagrab fallback changed: primary monitor crop, else refused (spec S4).
    #[test]
    fn game_args_unchanged_except_fallback() {
        let caps = InputCaps { gfxcapture: false, window_on_primary: Some((100, 50, 1281, 721)) };
        let a = build_args(&game(false, None), Encoder::Nvenc, true, Path::new("out.mp4"), &caps).unwrap();
        assert!(in_order(&a, &["-f lavfi -i ddagrab=output_idx=0:framerate=60:offset_x=100:offset_y=50:video_size=1280x720", "-preset p1"]), "{a:?}");
        assert!(!a.iter().any(|x| x == "-fps_mode"), "{a:?}");
        let off = InputCaps { gfxcapture: false, window_on_primary: None };
        assert_eq!(build_args(&game(false, None), Encoder::Nvenc, true, Path::new("out.mp4"), &off), Err(NO_GFX_WINDOW.to_string()));
    }

    #[test]
    fn area_args() {
        let a = inp(CaptureSource::Area { hmonitor: 65537, crop: [10, 20, 30, 40] }, GFX).unwrap();
        assert_eq!(a, "-f lavfi -i gfxcapture=hmonitor=65537:crop_left=10:crop_top=20:crop_right=30:crop_bottom=40:max_framerate=60:capture_cursor=1,fps=60");
    }

    #[test]
    fn area_without_gfx_is_refused_with_no_gfx_area() {
        let src = CaptureSource::Area { hmonitor: 1, crop: [0; 4] };
        assert_eq!(inp(src, InputCaps { gfxcapture: false, window_on_primary: Some((0, 0, 100, 100)) }), Err(NO_GFX_AREA.into()));
    }

    #[test]
    fn window_args_gfx() {
        let caps = InputCaps { gfxcapture: true, window_on_primary: Some((0, 0, 10, 10)) };
        assert_eq!(inp(CaptureSource::Window { hwnd: 4242 }, caps).unwrap(), "-f lavfi -i gfxcapture=hwnd=4242:max_framerate=60:capture_cursor=1,fps=60");
    }

    #[test]
    fn window_fallback_only_on_primary() {
        let on = InputCaps { gfxcapture: false, window_on_primary: Some((8, 16, 640, 480)) };
        assert_eq!(inp(CaptureSource::Window { hwnd: 1 }, on).unwrap(), "-f lavfi -i ddagrab=output_idx=0:framerate=60:offset_x=8:offset_y=16:video_size=640x480");
        assert_eq!(inp(CaptureSource::Window { hwnd: 1 }, InputCaps::default()), Err(NO_GFX_WINDOW.into()));
    }

    #[test]
    fn device_args() {
        let src = CaptureSource::Device {
            video: "@device_pnp_x".into(),
            audio: Some("@device_cm_y".into()),
            fmt: Some(DevFmt { w: 1920, h: 1080, fps: 60, codec: "mjpeg".into() }),
        };
        let s = Settings { source: src, ..Settings::default() };
        let a = ba(&s, Encoder::Nvenc, true);
        assert!(in_order(&a, &[
            "-f dshow -rtbufsize 512M -thread_queue_size 1024 -video_size 1920x1080 -framerate 60 -vcodec mjpeg -i video=@device_pnp_x:audio=@device_cm_y",
            "-map 0:v -map 0:a",
            "-vf format=yuv420p",
            "-c:v hevc_nvenc",
            "-c:a aac",
        ]), "{a:?}");
        assert!(a.iter().any(|x| x == "video=@device_pnp_x:audio=@device_cm_y"), "one argv element");
        assert!(!a.iter().any(|x| x == "pipe:0" || x == "-shortest" || x.contains("hwdownload")), "{a:?}");
        let sw = ba(&s, Encoder::Software, true);
        assert!(!sw.iter().any(|x| x.contains("hwdownload")), "{sw:?}");
    }

    #[test]
    fn dshow_input_rejects_quote_colon_control_and_long() {
        assert_eq!(dshow_input("@device_pnp_x", None).unwrap(), "video=@device_pnp_x");
        let long = "x".repeat(513);
        for bad in ["", "a\"b", "cam:1", "a\nb", "a\u{7}b", long.as_str()] {
            assert!(dshow_input(bad, None).is_err(), "{bad:?}");
            assert!(dshow_input("@ok", Some(bad)).is_err(), "audio {bad:?}");
        }
        assert!(dshow_input(&"x".repeat(512), None).is_ok());
    }

    #[test]
    fn audio_only_args() {
        let s = Settings { source: CaptureSource::AudioOnly, ..Settings::default() };
        let a = build_args(&s, Encoder::Nvenc, true, Path::new("out.m4a"), &GFX).unwrap();
        assert_eq!(a.join(" "), "-y -f f32le -ar 48000 -ac 2 -i pipe:0 -c:a aac -b:a 192k -frag_duration 1000000 -movflags +frag_keyframe+empty_moov+default_base_moof -f mp4 out.m4a");
        assert!(!a.iter().any(|x| x == "0:v" || x == "-c:v"), "{a:?}");
    }

    #[test]
    fn device_without_audio_pipes_the_users_sound() {
        let src = CaptureSource::Device { video: "@v".into(), audio: None, fmt: None };
        let s = Settings { source: src, ..Settings::default() };
        let a = ba(&s, Encoder::Nvenc, true);
        assert!(in_order(&a, &["-i video=@v", "-f f32le -ar 48000 -ac 2 -i pipe:0", "-map 0:v -map 1:a", "-vf format=yuv420p", "-c:a aac -b:a 160k", "-shortest"]), "{a:?}");
        let silent = ba(&s, Encoder::Nvenc, false);
        assert!(!silent.iter().any(|x| x == "pipe:0" || x == "-c:a" || x == "-shortest"), "{silent:?}");
    }

    #[test]
    fn audio_only_without_a_sound_source_is_refused() {
        let s = Settings { source: CaptureSource::AudioOnly, audio: AudioSource::None, ..Settings::default() };
        assert_eq!(build_args(&s, Encoder::Nvenc, true, Path::new("o.m4a"), &GFX), Err(NO_AUDIO_SOURCE.to_string()));
    }

    #[test]
    fn fullscreen_args_unchanged() {
        assert_eq!(inp(CaptureSource::Fullscreen, InputCaps::default()).unwrap(), "-f lavfi -i ddagrab=output_idx=0:framerate=60");
    }

    #[test]
    fn recording_args_use_chosen_encoder() {
        let s = Settings::default();
        for (enc, name) in [(Encoder::Nvenc, "hevc_nvenc"), (Encoder::Amf, "hevc_amf"), (Encoder::Software, "libx265")] {
            let a = ba(&s, enc, false);
            assert!(in_order(&a, &["-c:v", name]), "{name}: {a:?}");
            assert_eq!(a.iter().filter(|x| x.ends_with("_nvenc") || x.ends_with("_amf") || x.starts_with("libx26")).count(), 1, "{a:?}");
        }
        let h264 = Settings { codec: Codec::H264, ..s };
        assert!(in_order(&ba(&h264, Encoder::Amf, false), &["-c:v h264_amf"]));
    }

    #[test]
    fn auto_recording_args_are_byte_identical_to_the_base() {
        // golden taken from 510130b, where this file is byte-identical to HEAD (`git diff 510130b HEAD -- src/engine/ffmpeg_args.rs` is empty)
        let a = ba(&Settings::default(), Encoder::Nvenc, false);
        assert_eq!(a.join(" "), "-y -f lavfi -i ddagrab=output_idx=0:framerate=60 -map 0:v -c:v hevc_nvenc -rc vbr -cq 28 -b:v 0 -bf 0 -frag_duration 1000000 -movflags +frag_keyframe+empty_moov+default_base_moof out.mp4");
    }

    #[test]
    fn game_software_keeps_hwdownload_and_ultrafast() {
        let a = ba(&game(true, None), Encoder::Software, true);
        assert!(in_order(&a, &["-fps_mode cfr", "-vf hwdownload,format=bgra", "-c:v libx264", "-preset ultrafast", "-bf 0"]), "{a:?}");
        assert_eq!(game_codec_tail(Encoder::Amf), ["-quality", "speed"]);
    }

    #[test]
    fn non_game_args_have_no_game_options() {
        let a = ba(&Settings::default(), Encoder::Nvenc, true);
        assert!(!a.iter().any(|x| x == "-preset" || x == "-fps_mode" || x.contains("gfxcapture")), "{a:?}");
    }

    #[test]
    fn no_audio_has_no_pipe_and_no_shortest() {
        let s = Settings::default();
        let a = ba(&s, Encoder::Nvenc, false);
        assert!(!a.iter().any(|x| x == "pipe:0" || x == "-shortest" || x == "-c:a" || x == "1:a"), "{a:?}");
        assert!(in_order(&a, &["-map 0:v", "-c:v hevc_nvenc", "out.mp4"]), "{a:?}");
    }

    /// Golden argv of every capture-input arm, pinned before the `video_input` seam (L0.6) moved the builders.
    #[test]
    fn capture_input_argv_is_pinned() {
        let gfx = InputCaps { gfxcapture: true, window_on_primary: Some((8, 16, 640, 480)) };
        let fallback = InputCaps { gfxcapture: false, window_on_primary: Some((100, 50, 1281, 721)) };
        let dev = |video: &str, audio: Option<&str>, fmt| CaptureSource::Device { video: video.into(), audio: audio.map(String::from), fmt };
        let mjpeg = DevFmt { w: 1920, h: 1080, fps: 60, codec: "mjpeg".into() };
        let raw = DevFmt { w: 640, h: 480, fps: 30, codec: "rawvideo".into() };
        let pins: Vec<(&str, Result<Vec<String>, String>, &str)> = vec![
            ("fullscreen", input_args(&CaptureSource::Fullscreen, 60, &InputCaps::default()), "-f lavfi -i ddagrab=output_idx=0:framerate=60"),
            ("area", input_args(&CaptureSource::Area { hmonitor: 65537, crop: [10, 20, 30, 40] }, 30, &gfx), "-f lavfi -i gfxcapture=hmonitor=65537:crop_left=10:crop_top=20:crop_right=30:crop_bottom=40:max_framerate=30:capture_cursor=1,fps=30"),
            ("window gfxcapture", input_args(&CaptureSource::Window { hwnd: 4242 }, 60, &gfx), "-f lavfi -i gfxcapture=hwnd=4242:max_framerate=60:capture_cursor=1,fps=60"),
            ("window ddagrab fallback", input_args(&CaptureSource::Window { hwnd: 1 }, 60, &fallback), "-f lavfi -i ddagrab=output_idx=0:framerate=60:offset_x=100:offset_y=50:video_size=1280x720"),
            ("dshow mjpeg with audio", input_args(&dev("@device_pnp_x", Some("@device_cm_y"), Some(mjpeg)), 60, &gfx), "-f dshow -rtbufsize 512M -thread_queue_size 1024 -video_size 1920x1080 -framerate 60 -vcodec mjpeg -i video=@device_pnp_x:audio=@device_cm_y"),
            ("dshow rawvideo no audio", input_args(&dev("@v", None, Some(raw)), 60, &gfx), "-f dshow -rtbufsize 512M -thread_queue_size 1024 -video_size 640x480 -framerate 30 -i video=@v"),
            ("dshow bare", input_args(&dev("@v", None, None), 60, &gfx), "-f dshow -rtbufsize 512M -thread_queue_size 1024 -i video=@v"),
            ("audio only", input_args(&CaptureSource::AudioOnly, 60, &gfx), "-f f32le -ar 48000 -ac 2 -i pipe:0"),
            ("game window scaled", game_input(&GameCapture { hwnd: 4242, window: true, monitor_idx: 1, out_size: Some((1920, 1080)) }, 60, &gfx), "-f lavfi -i gfxcapture=hwnd=4242:max_framerate=60:width=1920:height=1080:resize_mode=scale_aspect,fps=60"),
            ("game window", game_input(&GameCapture { hwnd: 4242, window: true, monitor_idx: 1, out_size: None }, 30, &gfx), "-f lavfi -i gfxcapture=hwnd=4242:max_framerate=30,fps=30"),
            ("game monitor fallback", game_input(&GameCapture { hwnd: 4242, window: false, monitor_idx: 1, out_size: None }, 60, &fallback), "-f lavfi -i ddagrab=output_idx=0:framerate=60:offset_x=100:offset_y=50:video_size=1280x720"),
        ];
        for (name, got, want) in pins {
            assert_eq!(got.map(|a| a.join(" ")), Ok(want.to_string()), "{name}");
        }
        // an element count check: the device name stays one argv element
        let a = input_args(&dev("@v", Some("@a"), None), 60, &gfx).unwrap();
        assert_eq!(a.last().map(String::as_str), Some("video=@v:audio=@a"));
    }
}
