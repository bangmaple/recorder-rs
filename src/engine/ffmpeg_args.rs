use super::video_input::{for_game_on, for_source_with};
use super::CaptureSource;
use crate::settings::{AudioSource, Codec, Quality, Settings};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Encoder {
    Nvenc,
    Amf,
    Software,
    /// Linux VA-API (Intel, AMD): frames are uploaded to the render node `vaapi_node` names.
    Vaapi,
    /// macOS VideoToolbox.
    Videotoolbox,
    /// Intel Quick Sync (Windows auto order).
    Qsv,
}

/// CRF-style quality. AV1 is the libsvtav1 CRF table (0-63).
pub fn quality_value(codec: Codec, q: Quality) -> u32 {
    if codec == Codec::Av1 {
        return match q {
            Quality::Small => 40,
            Quality::Balanced => 34,
            Quality::High => 28,
        };
    }
    let hevc = match q {
        Quality::Small => 32,
        Quality::Balanced => 28,
        Quality::High => 23,
    };
    match codec {
        Codec::Hevc => hevc,
        Codec::H264 => hevc - 3,
        Codec::Av1 => hevc,
    }
}

/// The software encoder `codec` needs, given which encoder names this ffmpeg can run: H.264 prefers `libx264` and falls
/// back to the BSD `libopenh264`; HEVC has only `libx265`.
pub fn software_name(codec: Codec, available: &dyn Fn(&str) -> bool) -> Option<&'static str> {
    let candidates: &[&'static str] = match codec {
        Codec::H264 => &["libx264", "libopenh264"],
        Codec::Hevc => &["libx265"],
        Codec::Av1 => &["libsvtav1"],
    };
    candidates.iter().copied().find(|n| available(n))
}

/// What the probe resolved `Encoder::Software` to, per codec (`ffmpeg::software_encoder` fills it). Until then the
/// historical names apply, so Windows argv and every pure test are unchanged.
pub(crate) type SoftwareCache = std::sync::Mutex<Vec<(Codec, &'static str)>>;
pub(crate) static SOFTWARE: SoftwareCache = std::sync::Mutex::new(Vec::new());

/// The cached probe answer for `codec`, if any.
pub(crate) fn cached_software(cache: &SoftwareCache, codec: Codec) -> Option<&'static str> {
    cache.lock().ok()?.iter().find(|(c, _)| *c == codec).map(|(_, n)| *n)
}

/// What `encoder_name` uses. Unit tests see only the per-thread `with_software` override, never the process cache, so
/// a test that ran the real trial encode cannot change what the pure argv tests of other threads expect.
#[cfg(not(test))]
fn resolved_software(codec: Codec) -> Option<&'static str> {
    cached_software(&SOFTWARE, codec)
}

#[cfg(test)]
fn resolved_software(_codec: Codec) -> Option<&'static str> {
    TEST_SOFTWARE.with(|t| t.get())
}

#[cfg(test)]
thread_local! {
    static TEST_SOFTWARE: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) };
}

/// `libopenh264` has no CRF: a bitrate scaled from the CRF-style quality, pixels and fps. Balanced 1080p30 = 6000.
pub fn openh264_kbps(q: Quality, w: u32, h: u32, fps: u32) -> u32 {
    // +6 CRF halves the bitrate; Balanced H.264 (CRF 25) at 1080p30 is the 6000 kbps anchor
    let crf = quality_value(Codec::H264, q) as f64;
    let scale = (w as f64 * h as f64 / (1920.0 * 1080.0)) * (fps as f64 / 30.0);
    (6000.0 * scale * 2f64.powf((25.0 - crf) / 6.0)).round().clamp(500.0, 100_000.0) as u32
}

pub fn encoder_name(codec: Codec, enc: Encoder) -> &'static str {
    match (codec, enc) {
        (Codec::Av1, Encoder::Nvenc) => "av1_nvenc",
        (Codec::Av1, Encoder::Amf) => "av1_amf",
        (Codec::Av1, Encoder::Qsv) => "av1_qsv",
        (Codec::Av1, Encoder::Vaapi) => "av1_vaapi",
        // no such encoder in the mac builds: its trial fails, so AV1 is not offered there
        (Codec::Av1, Encoder::Videotoolbox) => "av1_videotoolbox",
        (Codec::Av1, Encoder::Software) => "libsvtav1",
        (Codec::Hevc, Encoder::Qsv) => "hevc_qsv",
        (Codec::H264, Encoder::Qsv) => "h264_qsv",
        (Codec::Hevc, Encoder::Nvenc) => "hevc_nvenc",
        (Codec::H264, Encoder::Nvenc) => "h264_nvenc",
        (Codec::Hevc, Encoder::Amf) => "hevc_amf",
        (Codec::H264, Encoder::Amf) => "h264_amf",
        (Codec::Hevc, Encoder::Vaapi) => "hevc_vaapi",
        (Codec::H264, Encoder::Vaapi) => "h264_vaapi",
        (Codec::Hevc, Encoder::Videotoolbox) => "hevc_videotoolbox",
        (Codec::H264, Encoder::Videotoolbox) => "h264_videotoolbox",
        (Codec::Hevc, Encoder::Software) => resolved_software(Codec::Hevc).unwrap_or("libx265"),
        (Codec::H264, Encoder::Software) => resolved_software(Codec::H264).unwrap_or("libx264"),
    }
}

/// `-c:v` arguments for an H.264 encoder this ffmpeg has, for test fixtures: `libx264`, else `libopenh264` (Fedora's
/// ffmpeg has no x264). The `tests/common::h264_args` twin for unit tests.
#[cfg(test)]
pub(crate) fn test_h264_args() -> Vec<&'static str> {
    static HAS_X264: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let x264 = *HAS_X264.get_or_init(|| {
        std::process::Command::new("ffmpeg")
            .args(["-hide_banner", "-encoders"])
            .stdin(std::process::Stdio::null())
            .output()
            .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("libx264"))
    });
    if x264 { vec!["-c:v", "libx264"] } else { vec!["-c:v", "libopenh264", "-b:v", "2M"] }
}

pub const OPENH264: &str = "libopenh264";

/// The render node used when no probe has run (or none worked): the first one on nearly every machine.
pub const DEFAULT_VAAPI_NODE: &str = "/dev/dri/renderD128";

/// The filter tail every VA-API encode needs after the input (x11grab `bgr0` or the raw `bgra` pipe): to NV12 in system
/// memory, then to a VA-API surface on the device named by `-vaapi_device`.
pub const VAAPI_FILTER: &str = "format=nv12,hwupload";

/// `VAAPI_FILTER` converts to NV12 on the CPU. For BGR input up to 1440p the GPU does it for about half the CPU time;
/// above that the upload of full BGR frames is too slow on small GPUs.
pub fn vaapi_filter(bgr: bool, size: Option<(u32, u32)>) -> &'static str {
    match size {
        Some((w, h)) if bgr && w <= 2560 && h <= 1440 => "hwupload,scale_vaapi=format=nv12",
        _ => VAAPI_FILTER,
    }
}

/// D3D11 capture frames mapped to Quick Sync and converted there, without a trip through system memory.
pub const QSV_FILTER: &str = "hwmap=derive_device=qsv,format=qsv,vpp_qsv=format=nv12";

/// The `-vf` of a video recording, if it needs one. `device`: camera frames (RGB/YUYV); else the capture or the frame
/// pipe. `size`: the captured size when known; `to`: the output size when it is smaller.
pub fn video_filter(windows: bool, vaapi: bool, device: bool, enc: Encoder, size: Option<(u32, u32)>, to: Option<(u32, u32)>) -> Option<String> {
    let scale = to.map(|(w, h)| format!("scale={w}:{h}"));
    let scaled = |tail: &str| scale.iter().map(String::as_str).chain([tail]).collect::<Vec<_>>().join(",");
    if vaapi {
        // x11grab, the raw pipe and device frames alike: to NV12, then up to the GPU (the encoder takes no system frames)
        return Some(match (vaapi_filter(!device, size), to) {
            (VAAPI_FILTER, _) => scaled(VAAPI_FILTER),
            (gpu, None) => gpu.to_string(),
            (_, Some((w, h))) => format!("hwupload,scale_vaapi=w={w}:h={h}:format=nv12"),
        });
    }
    if device {
        // RGB/YUYV device frames -> 4:2:0, which every player decodes
        return Some(scaled("format=yuv420p"));
    }
    if matches!(enc, Encoder::Software | Encoder::Qsv) && windows {
        // ddagrab and gfxcapture yield D3D11 frames; the software encoder needs them in system memory (x11grab already does).
        return Some(["hwdownload,format=bgra"].into_iter().chain(scale.as_deref()).collect::<Vec<_>>().join(","));
    }
    scale
}

/// The `renderD*` nodes among the entries of `/dev/dri` (`read_dir` lists them), sorted by name so the order is stable.
pub fn vaapi_nodes(read_dir: &dyn Fn() -> Vec<PathBuf>) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = read_dir().into_iter().filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("renderD"))).collect();
    v.sort();
    v
}

/// The global ffmpeg option that selects the VA-API device; the filter tail is `VAAPI_FILTER` (an output option, so it
/// cannot be part of this input-side list).
pub fn vaapi_input_args(node: &Path) -> Vec<String> {
    vec!["-vaapi_device".into(), node.to_string_lossy().into_owned()]
}

/// The working render node per codec, filled by the probe (`ffmpeg::vaapi_node_for`). One node may encode H.264 and not
/// HEVC, so the answer is per codec.
pub(crate) type VaapiCache = std::sync::Mutex<Vec<(Codec, PathBuf)>>;
pub(crate) static VAAPI: VaapiCache = std::sync::Mutex::new(Vec::new());

pub(crate) fn cached_vaapi(cache: &VaapiCache, codec: Codec) -> Option<PathBuf> {
    cache.lock().ok()?.iter().find(|(c, _)| *c == codec).map(|(_, n)| n.clone())
}

/// Like `resolved_software`: unit tests never see the process cache.
#[cfg(not(test))]
fn resolved_vaapi(codec: Codec) -> Option<PathBuf> {
    cached_vaapi(&VAAPI, codec)
}

#[cfg(test)]
fn resolved_vaapi(_codec: Codec) -> Option<PathBuf> {
    TEST_VAAPI.with(|t| t.borrow().clone())
}

#[cfg(test)]
thread_local! {
    static TEST_VAAPI: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// The render node a VA-API recording of `codec` uses: the probed one, else the default.
pub(crate) fn vaapi_node(codec: Codec) -> PathBuf {
    resolved_vaapi(codec).unwrap_or_else(|| PathBuf::from(DEFAULT_VAAPI_NODE))
}

/// Test seam: pretend the probe resolved `Encoder::Software` to `name` on this thread (tests run one per thread).
#[cfg(test)]
pub(crate) fn with_software<R>(name: &'static str, f: impl FnOnce() -> R) -> R {
    TEST_SOFTWARE.with(|t| t.set(Some(name)));
    let r = f();
    TEST_SOFTWARE.with(|t| t.set(None));
    r
}

/// Per-encoder video codec tail shared by recording and editor export.
#[cfg(test)]
pub fn video_codec_args(codec: Codec, quality: Quality, enc: Encoder) -> Vec<String> {
    video_codec_args_sized(codec, quality, enc, (1920, 1080, 30))
}

/// `video_codec_args` for an output of `(w, h, fps)`; only `libopenh264` (bitrate, no CRF) looks at the size.
pub fn video_codec_args_sized(codec: Codec, quality: Quality, enc: Encoder, (w, h, fps): (u32, u32, u32)) -> Vec<String> {
    let mut q = quality_value(codec, quality);
    // AV1 hardware quantizer scales differ from the libsvtav1 CRF: NVENC CQ 0-63, AMF and VA-API QP 0-255, QSV 1-51
    if codec == Codec::Av1 {
        q = match enc {
            Encoder::Amf | Encoder::Vaapi => q * 3,
            Encoder::Qsv => q - 6,
            _ => q,
        };
    }
    let qv = q.to_string();
    let kbps = format!("{}k", openh264_kbps(quality, w, h, fps));
    let tail: &[&str] = match enc {
        Encoder::Nvenc => &["-rc", "vbr", "-cq", &qv, "-b:v", "0"],
        Encoder::Amf => &["-rc", "cqp", "-qp_i", &qv, "-qp_p", &qv],
        // constant-QP: Intel iHD and Mesa radeonsi both do it for H.264 and HEVC; the frames are NV12 surfaces already
        Encoder::Vaapi => &["-rc_mode", "CQP", "-qp", &qv],
        // VideoToolbox has no CRF: the same bitrate scale as libopenh264
        Encoder::Videotoolbox => &["-b:v", &kbps, "-pix_fmt", "yuv420p"],
        Encoder::Qsv => &["-global_quality", &qv, "-preset", "veryfast", "-pix_fmt", "nv12"],
        Encoder::Software if codec == Codec::Av1 => &["-crf", &qv, "-preset", "8", "-pix_fmt", "yuv420p"],
        Encoder::Software if encoder_name(codec, enc) == OPENH264 => &["-b:v", &kbps, "-pix_fmt", "yuv420p"],
        Encoder::Software => &["-crf", &qv, "-pix_fmt", "yuv420p"],
    };
    // Apple's players decode HEVC in MP4/MOV only as `hvc1`; ffmpeg would write `hev1`
    let tag: &[&str] = if codec == Codec::Hevc { &["-tag:v", "hvc1"] } else { &[] };
    ["-c:v", encoder_name(codec, enc)]
        .iter()
        .chain(tail)
        .chain(tag)
        .map(|x| x.to_string())
        .collect()
}

/// Encoder threads of the software fallback: half the cores, at most 8 (all cores starve the recorded program and take
/// several times the memory for no more speed).
pub fn software_threads(cores: usize) -> u32 {
    (cores / 2).clamp(1, 8) as u32
}

/// Preset and thread cap of a software encode (hardware and game recordings have their own).
pub(crate) fn software_load_args(s: &Settings, enc: Encoder) -> Vec<String> {
    let mut a = Vec::new();
    if enc != Encoder::Software {
        return a;
    }
    if s.game.is_none() {
        // real time on a CPU that has no GPU encoder to lean on
        match encoder_name(s.codec, enc) {
            "libx264" => a.extend(["-preset", "veryfast"].map(String::from)),
            "libx265" => a.extend(["-preset", "superfast"].map(String::from)),
            _ => {}
        }
    }
    // x264 and x265 hold some 20 pictures back (lookahead, frame threads): 5 s of a slow screen grab. ffmpeg reads the
    // sound no further than the encoded video, so it falls that far behind and the video runs past it at stop.
    if matches!(encoder_name(s.codec, enc), "libx264" | "libx265") {
        a.extend(["-tune", "zerolatency"].map(String::from));
    }
    if s.fps_auto {
        let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
        a.extend(["-threads".into(), software_threads(cores).to_string()]);
    }
    a
}

/// Game presets favour a low load on the game: the fastest encoder preset.
pub fn game_codec_tail(enc: Encoder) -> &'static [&'static str] {
    match enc {
        Encoder::Nvenc => &["-preset", "p1"],
        Encoder::Amf => &["-quality", "speed"],
        Encoder::Software => &["-preset", "ultrafast"],
        // already veryfast in the codec tail
        Encoder::Qsv => &[],
        // games are Windows-only; neither has a preset the fast path needs
        Encoder::Vaapi => &[],
        Encoder::Videotoolbox => &["-realtime", "1"],
    }
}

pub const NO_GFX_AREA: &str = "This ffmpeg build cannot record an area; update ffmpeg (9.0 or newer)"; // tr
pub const NO_GFX_WINDOW: &str = "This ffmpeg build cannot record a single window; update ffmpeg"; // tr
pub const NO_AUDIO_SOURCE: &str = "Turn on system sound or the microphone to record audio"; // tr
const MAX_DSHOW_NAME: usize = 512;

/// What GDI capture (`gdigrab`) records: Windows' fallback where Direct3D 11 capture does not work (virtual GPUs).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Gdi {
    /// A rectangle of the virtual desktop (x, y, w, h); None: all of it.
    Desktop(Option<(i32, i32, u32, u32)>),
    Window(u64),
}

fn gdi_input(g: Gdi, fps: u32) -> Vec<String> {
    let mut a: Vec<String> = ["-f", "gdigrab", "-framerate"].map(String::from).to_vec();
    a.push(fps.to_string());
    match g {
        Gdi::Desktop(rect) => {
            if let Some((x, y, w, h)) = rect {
                a.extend(["-offset_x".into(), x.to_string(), "-offset_y".into(), y.to_string(), "-video_size".into(), format!("{w}x{h}")]);
            }
            a.extend(["-i", "desktop"].map(String::from));
        }
        Gdi::Window(hwnd) => a.extend(["-i".into(), format!("hwnd={hwnd}")]),
    }
    a
}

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

/// The input part of the argv for one capture source (no output options). Only integers and validated names enter.
pub fn input_args(src: &CaptureSource, fps: u32, caps: &InputCaps) -> Result<Vec<String>, String> {
    super::video_input::for_source(src, fps, caps)
}

/// One-second fragments, each written out as it closes: a killed ffmpeg or app leaves a playable file. Without
/// `-flush_packets` up to 256 KiB (all of a quiet recording) waits in ffmpeg's write buffer.
const FRAG: [&str; 6] = ["-frag_duration", "1000000", "-movflags", "+frag_keyframe+empty_moov+default_base_moof", "-flush_packets", "1"];

pub fn build_args(s: &Settings, enc: Encoder, with_audio: bool, out: &Path, caps: &InputCaps) -> Result<Vec<String>, String> {
    build_args_with(cfg!(windows), super::video_input::x11_display().as_deref(), s, enc, with_audio, out, caps, None)
}

/// `build_args` for a frame source that feeds ffmpeg itself (the PipeWire raw pipe on fd 3): `video_in` replaces the
/// capture input (see `video_input::pipe::args`); everything after the inputs is the usual argv.
pub fn build_args_piped(s: &Settings, enc: Encoder, with_audio: bool, out: &Path, video_in: Vec<String>) -> Result<Vec<String>, String> {
    build_args_with(cfg!(windows), None, s, enc, with_audio, out, &InputCaps::default(), Some(video_in))
}

/// `build_args` for a chosen capture backend family: the tests pin the Windows argv on every OS.
#[cfg(test)]
fn build_args_on(windows: bool, s: &Settings, enc: Encoder, with_audio: bool, out: &Path, caps: &InputCaps) -> Result<Vec<String>, String> {
    build_args_with(windows, None, s, enc, with_audio, out, caps, None)
}

/// `build_args_on` with the X display of the session (None: no X server).
#[allow(clippy::too_many_arguments)]
fn build_args_with(windows: bool, display: Option<&str>, s: &Settings, enc: Encoder, with_audio: bool, out: &Path, caps: &InputCaps, video_in: Option<Vec<String>>) -> Result<Vec<String>, String> {
    let out = out.to_string_lossy().into_owned();
    let mut a: Vec<String> = vec!["-y".into()];
    let vaapi = enc == Encoder::Vaapi && s.source != CaptureSource::AudioOnly;
    if vaapi {
        a.extend(vaapi_input_args(&vaapi_node(s.codec)));
    }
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
    let piped = video_in.is_some();
    a.extend(match (video_in, &s.game) {
        (Some(v), _) => v,
        (None, None) if s.gdi.is_some() => s.gdi.map(|g| gdi_input(g, s.fps)).unwrap_or_default(),
        (None, Some(g)) => for_game_on(windows, g, s.fps.min(60), caps)?,
        (None, None) => for_source_with(windows, display, &s.source, s.fps, caps)?,
    });
    // a dshow device that has audio brings its own sound in the same input: no pipe then; one without gets the user's sound piped
    let pipe = with_audio && !device_audio;
    if pipe {
        // a game stalls the machine in bursts: a deeper audio queue keeps the pipe from backing up into the capture
        if s.game.is_some() {
            a.extend(["-thread_queue_size", "1024"].map(String::from));
        }
        // raw samples need no probing; without this ffmpeg 8.0 reads 5 s of sound before it starts (the picture froze).
        // Windows keeps its argv: the ffmpeg it uses does not.
        if !windows {
            a.extend(["-probesize", "32", "-analyzeduration", "0"].map(String::from));
        }
        a.extend(input_args(&CaptureSource::AudioOnly, s.fps, caps)?);
    }
    a.extend(["-map", "0:v"].map(String::from));
    if pipe {
        a.extend(["-map", "1:a"].map(String::from));
    } else if device_audio {
        a.extend(["-map", "0:a"].map(String::from));
    }
    // the frame pipe sends a picture when it changes: ffmpeg repeats it to the constant rate the editor expects
    if piped {
        a.extend(["-fps_mode".into(), "cfr".into(), "-r".into(), s.fps.to_string()]);
    }
    // a window that is minimised or hidden delivers no frames: repeat the last one so video keeps the audio's length
    if s.game.is_some_and(|g| g.window) {
        a.extend(["-fps_mode", "cfr"].map(String::from));
    }
    // pictures the app delivers itself are in system memory already
    let gpu_frames = windows && !piped;
    let zero_copy = gpu_frames && !device && enc == Encoder::Qsv && s.qsv_zero_copy && s.scale_to.is_none();
    if s.gdi.is_some() {
        // system-memory frames (nothing to download); a window may have odd sides, which 4:2:0 cannot take
        let scale = s.scale_to.map(|(w, h)| format!(",scale={w}:{h}")).unwrap_or_default();
        a.extend(["-vf".to_string(), format!("crop=trunc(iw/2)*2:trunc(ih/2)*2{scale}")]);
    } else if zero_copy {
        a.extend(["-vf", QSV_FILTER].map(String::from));
    } else if let Some(f) = video_filter(gpu_frames, vaapi, device, enc, s.capture_size, s.scale_to) {
        a.extend(["-vf".to_string(), f]);
    }
    let mut codec = video_codec_args_sized(s.codec, s.quality, enc, (1920, 1080, s.fps));
    // QSV surfaces already are NV12; naming a system pixel format would pull them back
    if let Some(i) = codec.iter().position(|x| x == "-pix_fmt").filter(|_| zero_copy) {
        codec.drain(i..i + 2);
    }
    a.extend(codec);
    // libopenh264 has no `-preset` (ffmpeg would refuse the option)
    if s.game.is_some() && !(enc == Encoder::Software && encoder_name(s.codec, enc) == OPENH264) {
        a.extend(game_codec_tail(enc).iter().map(|x| x.to_string()));
    }
    a.extend(software_load_args(s, enc));
    // h264_nvenc emits B-frames by default; with an audio pipe attached that stalls the whole pipeline (4 s recording -> 0.8 s).
    a.extend(["-bf", "0"].map(String::from));
    // Real-time x11grab frames plus piped sound: NVENC's default output delay holds packets back until the muxer's
    // interleave starves (2 s recording -> 0.37 s, speed 0.03x). Windows keeps its argv byte for byte.
    if !windows && enc == Encoder::Nvenc {
        a.extend(["-delay", "0"].map(String::from));
    }
    if pipe || device_audio {
        a.extend(["-c:a", "aac", "-b:a", "160k"].map(String::from));
    }
    if pipe {
        a.push("-shortest".into());
        // An encoder that holds frames back + `-shortest` + a stdin audio pipe stalls for the default 10 s buffer (see the
        // tests; NVENC, x264 and VA-API alike, on every OS): the sound not yet read at stop is lost with the video it covers
        a.extend(["-shortest_buf_duration", "0.3"].map(String::from));
    }
    a.extend(FRAG.map(String::from));
    a.push(out);
    Ok(a)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::video_input::ddagrab;
    use crate::settings::{DevFmt, GameCapture};

    const GFX: InputCaps = InputCaps { gfxcapture: true, window_on_primary: None };

    /// Real ffmpeg on silence fed in real time, killed like a crashed app: what had been recorded is on disk and plays.
    #[cfg(unix)]
    #[test]
    fn a_killed_ffmpeg_leaves_all_but_the_last_seconds_playable() {
        use std::io::Write;
        let d = std::env::temp_dir().join(format!("rrs-killed-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let out = d.join("quiet.m4a");
        let s = Settings { source: CaptureSource::AudioOnly, ..Settings::default() };
        let args = build_args(&s, Encoder::Software, true, &out, &InputCaps::default()).unwrap();
        let mut child = std::process::Command::new("ffmpeg").args(["-hide_banner", "-v", "error"]).args(args).stdin(std::process::Stdio::piped()).spawn().unwrap();
        let mut sound = child.stdin.take().unwrap();
        let t = std::time::Instant::now();
        for block in 1..=500u64 {
            sound.write_all(&[0u8; 3840]).unwrap(); // 10 ms of 48 kHz stereo f32
            std::thread::sleep(std::time::Duration::from_millis(block * 10).saturating_sub(t.elapsed()));
        }
        child.kill().unwrap();
        child.wait().unwrap();
        let secs = crate::editor::probe::probe_lenient(&out).map(|m| m.duration_s);
        let _ = std::fs::remove_dir_all(&d);
        assert!(secs.as_ref().is_ok_and(|s| *s >= 3.0), "5 s recorded, kept {secs:?}");
    }

    /// Real ffmpeg, a slow screen grab (4 pictures a second, as GDI gives on a virtual GPU) and sound fed in real time:
    /// an encoder that holds pictures back makes ffmpeg read the sound seconds late, and the video then runs past it.
    #[cfg(unix)]
    #[test]
    fn a_slow_screen_grab_keeps_video_and_sound_the_same_length() {
        use std::io::Write;
        for codec in [Codec::H264, Codec::Hevc] {
            let d = std::env::temp_dir().join(format!("rrs-slow-{}-{codec:?}", std::process::id()));
            std::fs::create_dir_all(&d).unwrap();
            let out = d.join("slow.mp4");
            let s = Settings { codec, fps: 4, ..Settings::default() };
            let screen = ["-re", "-f", "lavfi", "-i", "testsrc2=size=320x180:rate=4"].map(String::from).to_vec();
            let args = build_args_piped(&s, Encoder::Software, true, &out, screen).unwrap();
            let mut child = std::process::Command::new("ffmpeg").args(["-hide_banner", "-v", "error"]).args(args).stdin(std::process::Stdio::piped()).spawn().unwrap();
            let mut sound = child.stdin.take().unwrap();
            let t = std::time::Instant::now();
            for block in 1..=800u64 {
                sound.write_all(&[0u8; 3840]).unwrap(); // 10 ms of 48 kHz stereo f32
                std::thread::sleep(std::time::Duration::from_millis(block * 10).saturating_sub(t.elapsed()));
            }
            drop(sound);
            assert!(child.wait().unwrap().success());
            let secs = crate::editor::probe::probe_lenient(&out).map(|m| m.duration_s);
            let _ = std::fs::remove_dir_all(&d);
            // ffmpeg 8.0 ends HEVC up to 2 s past the sound here (9 ends within 1.5 s); the held-back stall is 10 s
            assert!(secs.as_ref().is_ok_and(|s| (7.0..10.5).contains(s)), "{codec:?}: 8 s recorded, file is {secs:?}");
        }
    }

    fn ba(s: &Settings, enc: Encoder, audio: bool) -> Vec<String> {
        build_args_on(true, s, enc, audio, Path::new("out.mp4"), &GFX).unwrap()
    }

    fn inp(src: CaptureSource, caps: InputCaps) -> Result<String, String> {
        ddagrab::input_args(&src, 60, &caps).map(|a| a.join(" "))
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

    #[cfg(windows)]
    #[test]
    fn the_public_build_args_is_the_windows_path() {
        let s = Settings::default();
        assert_eq!(build_args(&s, Encoder::Nvenc, true, Path::new("out.mp4"), &GFX), build_args_on(true, &s, Encoder::Nvenc, true, Path::new("out.mp4"), &GFX));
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
    fn software_name_prefers_libx264() {
        assert_eq!(software_name(Codec::H264, &|_| true), Some("libx264"));
        assert_eq!(software_name(Codec::Hevc, &|_| true), Some("libx265"));
    }

    #[test]
    fn software_name_falls_back_to_openh264() {
        assert_eq!(software_name(Codec::H264, &|n| n == "libopenh264"), Some("libopenh264"));
    }

    #[test]
    fn hevc_without_libx265_is_none() {
        assert_eq!(software_name(Codec::Hevc, &|n| n == "libx264" || n == "libopenh264"), None);
        assert_eq!(software_name(Codec::H264, &|_| false), None);
    }

    #[test]
    fn openh264_args_have_bitrate_not_crf() {
        assert_eq!(openh264_kbps(Quality::Balanced, 1920, 1080, 30), 6000);
        assert_eq!(openh264_kbps(Quality::Balanced, 1920, 1080, 60), 12000);
        assert!(openh264_kbps(Quality::High, 1920, 1080, 30) > 6000);
        assert!(openh264_kbps(Quality::Small, 1920, 1080, 30) < 6000);
        let a = with_software("libopenh264", || video_codec_args(Codec::H264, Quality::Balanced, Encoder::Software));
        assert_eq!(a[..2], ["-c:v", "libopenh264"]);
        assert!(a.iter().any(|x| x == "-b:v") && a.iter().any(|x| x == "-pix_fmt"), "{a:?}");
        assert!(!a.iter().any(|x| x == "-crf"), "{a:?}");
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
        let a = build_args_on(true, &game(false, None), Encoder::Nvenc, true, Path::new("out.mp4"), &caps).unwrap();
        assert!(in_order(&a, &["-f lavfi -i ddagrab=output_idx=0:framerate=60:offset_x=100:offset_y=50:video_size=1280x720", "-preset p1"]), "{a:?}");
        assert!(!a.iter().any(|x| x == "-fps_mode"), "{a:?}");
        let off = InputCaps { gfxcapture: false, window_on_primary: None };
        assert_eq!(build_args_on(true, &game(false, None), Encoder::Nvenc, true, Path::new("out.mp4"), &off), Err(NO_GFX_WINDOW.to_string()));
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
        let a = build_args_on(true, &s, Encoder::Nvenc, true, Path::new("out.m4a"), &GFX).unwrap();
        assert_eq!(a.join(" "), "-y -f f32le -ar 48000 -ac 2 -i pipe:0 -c:a aac -b:a 192k -frag_duration 1000000 -movflags +frag_keyframe+empty_moov+default_base_moof -flush_packets 1 -f mp4 out.m4a");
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
        assert_eq!(build_args_on(true, &s, Encoder::Nvenc, true, Path::new("o.m4a"), &GFX), Err(NO_AUDIO_SOURCE.to_string()));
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
        // golden taken from 510130b; `-tag:v hvc1` was added since
        let a = ba(&Settings::default(), Encoder::Nvenc, false);
        assert_eq!(a.join(" "), "-y -f lavfi -i ddagrab=output_idx=0:framerate=60 -map 0:v -c:v hevc_nvenc -rc vbr -cq 28 -b:v 0 -tag:v hvc1 -bf 0 -frag_duration 1000000 -movflags +frag_keyframe+empty_moov+default_base_moof -flush_packets 1 out.mp4");
    }

    #[test]
    fn windows_nvenc_recording_with_audio_is_byte_identical_to_the_base() {
        let a = ba(&Settings::default(), Encoder::Nvenc, true);
        assert_eq!(a.join(" "), "-y -f lavfi -i ddagrab=output_idx=0:framerate=60 -f f32le -ar 48000 -ac 2 -i pipe:0 -map 0:v -map 1:a -c:v hevc_nvenc -rc vbr -cq 28 -b:v 0 -tag:v hvc1 -bf 0 -c:a aac -b:a 160k -shortest -shortest_buf_duration 0.3 -frag_duration 1000000 -movflags +frag_keyframe+empty_moov+default_base_moof -flush_packets 1 out.mp4");
    }

    // x11grab frames arrive in real time with the sound on a pipe: NVENC's default output delay (it holds frames back
    // before emitting packets) then starves the muxer's audio/video interleave (2 s recording -> 0.37 s, speed 0.03x).
    #[test]
    fn linux_nvenc_recording_does_not_hold_frames_back() {
        let s = Settings::default();
        let lin = |enc| build_args_with(false, Some(":0"), &s, enc, true, Path::new("out.mp4"), &GFX, None).unwrap();
        assert!(in_order(&lin(Encoder::Nvenc), &["-c:v hevc_nvenc", "-bf 0", "-delay 0", "-c:a aac"]), "{:?}", lin(Encoder::Nvenc));
        for enc in [Encoder::Amf, Encoder::Software] {
            assert!(!lin(enc).iter().any(|x| x == "-delay"), "{enc:?}");
        }
        assert!(!ba(&s, Encoder::Nvenc, true).iter().any(|x| x == "-delay"), "the Windows argv is unchanged");
    }

    // `-shortest` holds video frames in the encoder sync queue until the audio catches up (default 10 s), while the audio
    // demuxer on stdin is throttled until the video packets reach the muxer: with NVENC that deadlock showed up in about a
    // third of the recordings (a part stalled ~10 s and kept 0.4 s of footage). A short bound breaks it.
    #[test]
    fn linux_nvenc_audio_pipe_bounds_the_shortest_buffer() {
        let s = Settings::default();
        let lin = |enc, audio| build_args_with(false, Some(":0"), &s, enc, audio, Path::new("out.mp4"), &GFX, None).unwrap();
        assert!(in_order(&lin(Encoder::Nvenc, true), &["-delay 0", "-c:a aac", "-shortest", "-shortest_buf_duration 0.3"]), "{:?}", lin(Encoder::Nvenc, true));
        assert!(!lin(Encoder::Nvenc, false).iter().any(|x| x == "-shortest_buf_duration"), "no audio pipe, no -shortest");
        for enc in [Encoder::Software, Encoder::Vaapi] {
            assert!(in_order(&lin(enc, true), &["-shortest", "-shortest_buf_duration 0.3"]), "{enc:?}: x264 and VA-API stall the same way");
        }
        for enc in [Encoder::Software, Encoder::Nvenc, Encoder::Amf, Encoder::Qsv] {
            assert!(in_order(&ba(&s, enc, true), &["-shortest", "-shortest_buf_duration 0.3"]), "{enc:?}: Windows loses the tail without it too");
        }
    }

    // The raw pipe input (PipeWire frames on fd 3) replaces the capture input; the rest of the argv is the Linux one.
    #[test]
    fn vaapi_nodes_sorted() {
        let ls = || ["card1", "renderD129", "by-path", "card0", "renderD128", "renderD130"].map(|n| PathBuf::from("/dev/dri").join(n)).to_vec();
        let n = vaapi_nodes(&ls);
        assert_eq!(n, ["/dev/dri/renderD128", "/dev/dri/renderD129", "/dev/dri/renderD130"].map(PathBuf::from));
        assert!(vaapi_nodes(&Vec::new).is_empty(), "no /dev/dri: no nodes");
        assert!(vaapi_nodes(&|| vec![PathBuf::from("/dev/dri/card0")]).is_empty(), "a card is not a render node");
    }

    #[test]
    fn vaapi_args_hwupload_after_format() {
        assert_eq!(vaapi_input_args(Path::new("/dev/dri/renderD128")), ["-vaapi_device", "/dev/dri/renderD128"]);
        let s = Settings::default();
        let x11 = build_args_with(false, Some(":0"), &s, Encoder::Vaapi, true, Path::new("out.mp4"), &GFX, None).unwrap();
        assert!(in_order(&x11, &["-vaapi_device /dev/dri/renderD128", "-f x11grab", "-i pipe:0", "-map 0:v", "-vf format=nv12,hwupload", "-c:v hevc_vaapi -rc_mode CQP -qp 28", "-bf 0", "-c:a aac"]), "{x11:?}");
        let j = x11.join(" ");
        assert!(!j.contains("-delay") && !j.contains("libx26") && !j.contains("-pix_fmt"), "{j}");
        let (fmt, up) = (j.find("format=nv12").unwrap(), j.find(",hwupload").unwrap());
        assert!(up > fmt && j.matches("hwupload").count() == 1, "hwupload follows format=nv12: {j}");
    }

    // PipeWire frames on fd 3 are raw BGRA: the same device and the same `format=nv12,hwupload` tail as x11grab.
    #[test]
    fn vaapi_works_with_the_raw_pipe_input_too() {
        let s = Settings { codec: Codec::H264, ..Settings::default() };
        let pipe_in = crate::engine::video_input::pipe::args();
        let a = build_args_with(false, None, &s, Encoder::Vaapi, true, Path::new("out.mp4"), &GFX, Some(pipe_in)).unwrap();
        assert!(in_order(&a, &["-vaapi_device /dev/dri/renderD128", "-f matroska -i pipe:3", "-i pipe:0", "-vf format=nv12,hwupload", "-c:v h264_vaapi -rc_mode CQP -qp 25"]), "{a:?}");
        assert!(a.iter().position(|x| x == "-vaapi_device").unwrap() < a.iter().position(|x| x == "-i").unwrap(), "the device is declared before the inputs");
        let silent = build_args_with(false, None, &s, Encoder::Vaapi, false, Path::new("out.mp4"), &GFX, Some(crate::engine::video_input::pipe::args())).unwrap();
        assert!(silent.join(" ").contains("-vf format=nv12,hwupload"), "{silent:?}");
    }

    #[test]
    fn vaapi_uses_the_probed_node_and_device_input_gets_the_same_tail() {
        let s = Settings { codec: Codec::H264, source: CaptureSource::Device { video: "@v".into(), audio: None, fmt: None }, ..Settings::default() };
        let a = TEST_VAAPI.with(|t| {
            *t.borrow_mut() = Some(PathBuf::from("/dev/dri/renderD129"));
            let a = build_args_on(true, &s, Encoder::Vaapi, false, Path::new("out.mp4"), &GFX).unwrap().join(" ");
            *t.borrow_mut() = None;
            a
        });
        assert!(a.starts_with("-y -vaapi_device /dev/dri/renderD129 "), "{a}");
        assert!(a.contains("-vf format=nv12,hwupload") && !a.contains("format=yuv420p"), "{a}");
    }

    /// Apple's players decode HEVC in MP4/MOV only under the `hvc1` tag; ffmpeg's default is `hev1`.
    #[test]
    fn every_hevc_encoder_tags_hvc1_and_no_other_codec_does() {
        use Encoder::*;
        for enc in [Nvenc, Amf, Qsv, Vaapi, Videotoolbox, Software] {
            for codec in [Codec::Hevc, Codec::H264, Codec::Av1] {
                let a = video_codec_args(codec, Quality::Balanced, enc).join(" ");
                assert_eq!(a.matches("-tag:v hvc1").count(), usize::from(codec == Codec::Hevc), "{codec:?} {enc:?}: {a}");
            }
        }
    }

    #[test]
    fn vaapi_and_videotoolbox_names_and_non_vaapi_argv_have_no_device() {
        assert_eq!(encoder_name(Codec::H264, Encoder::Vaapi), "h264_vaapi");
        assert_eq!(encoder_name(Codec::Hevc, Encoder::Vaapi), "hevc_vaapi");
        assert_eq!(encoder_name(Codec::H264, Encoder::Videotoolbox), "h264_videotoolbox");
        assert_eq!(encoder_name(Codec::Hevc, Encoder::Videotoolbox), "hevc_videotoolbox");
        let a = video_codec_args(Codec::Hevc, Quality::Balanced, Encoder::Videotoolbox).join(" ");
        assert!(a.starts_with("-c:v hevc_videotoolbox -b:v ") && a.contains("-tag:v hvc1"), "{a}");
        for enc in [Encoder::Nvenc, Encoder::Software, Encoder::Videotoolbox] {
            let j = build_args_with(false, Some(":0"), &Settings::default(), enc, true, Path::new("o.mp4"), &GFX, None).unwrap().join(" ");
            assert!(!j.contains("vaapi") && !j.contains("hwupload"), "{enc:?}: {j}");
        }
        // audio-only never opens a GPU
        let audio = Settings { source: CaptureSource::AudioOnly, ..Settings::default() };
        assert!(!build_args_on(false, &audio, Encoder::Vaapi, true, Path::new("o.m4a"), &GFX).unwrap().iter().any(|x| x.contains("vaapi")));
    }

    #[test]
    fn piped_video_input_replaces_the_capture_input() {
        let s = Settings::default();
        let pipe_in = crate::engine::video_input::pipe::args();
        let piped = |enc, audio| build_args_with(false, None, &s, enc, audio, Path::new("out.mp4"), &GFX, Some(pipe_in.clone())).unwrap();
        let a = piped(Encoder::Nvenc, true);
        let j = a.join(" ");
        assert!(j.starts_with("-y -probesize 32 -analyzeduration 0 -fpsprobesize 0 -f matroska -i pipe:3 -probesize 32 -analyzeduration 0 -f f32le"), "{j}");
        assert!(j.contains("-fps_mode cfr -r 60"), "uneven frame times become a constant rate: {j}");
        assert!(in_order(&a, &["-i pipe:3", "-i pipe:0", "-map 0:v", "-map 1:a", "-c:v hevc_nvenc", "-bf 0", "-delay 0", "-c:a aac", "-shortest"]), "{j}");
        assert!(!j.contains("ddagrab") && !j.contains("x11grab"), "{j}");
        let a = piped(Encoder::Software, false).join(" ");
        assert!(a.contains("-f matroska -i pipe:3") && a.contains("-map 0:v") && !a.contains("-map 1:a") && !a.contains("-vf"), "{a}");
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
            ("fullscreen", ddagrab::input_args(&CaptureSource::Fullscreen, 60, &InputCaps::default()), "-f lavfi -i ddagrab=output_idx=0:framerate=60"),
            ("area", ddagrab::input_args(&CaptureSource::Area { hmonitor: 65537, crop: [10, 20, 30, 40] }, 30, &gfx), "-f lavfi -i gfxcapture=hmonitor=65537:crop_left=10:crop_top=20:crop_right=30:crop_bottom=40:max_framerate=30:capture_cursor=1,fps=30"),
            ("window gfxcapture", ddagrab::input_args(&CaptureSource::Window { hwnd: 4242 }, 60, &gfx), "-f lavfi -i gfxcapture=hwnd=4242:max_framerate=60:capture_cursor=1,fps=60"),
            ("window ddagrab fallback", ddagrab::input_args(&CaptureSource::Window { hwnd: 1 }, 60, &fallback), "-f lavfi -i ddagrab=output_idx=0:framerate=60:offset_x=100:offset_y=50:video_size=1280x720"),
            ("dshow mjpeg with audio", ddagrab::input_args(&dev("@device_pnp_x", Some("@device_cm_y"), Some(mjpeg)), 60, &gfx), "-f dshow -rtbufsize 512M -thread_queue_size 1024 -video_size 1920x1080 -framerate 60 -vcodec mjpeg -i video=@device_pnp_x:audio=@device_cm_y"),
            ("dshow rawvideo no audio", ddagrab::input_args(&dev("@v", None, Some(raw)), 60, &gfx), "-f dshow -rtbufsize 512M -thread_queue_size 1024 -video_size 640x480 -framerate 30 -i video=@v"),
            ("dshow bare", ddagrab::input_args(&dev("@v", None, None), 60, &gfx), "-f dshow -rtbufsize 512M -thread_queue_size 1024 -i video=@v"),
            ("audio only", ddagrab::input_args(&CaptureSource::AudioOnly, 60, &gfx), "-f f32le -ar 48000 -ac 2 -i pipe:0"),
            ("game window scaled", ddagrab::game(&GameCapture { hwnd: 4242, window: true, monitor_idx: 1, out_size: Some((1920, 1080)) }, 60, &gfx), "-f lavfi -i gfxcapture=hwnd=4242:max_framerate=60:width=1920:height=1080:resize_mode=scale_aspect,fps=60"),
            ("game window", ddagrab::game(&GameCapture { hwnd: 4242, window: true, monitor_idx: 1, out_size: None }, 30, &gfx), "-f lavfi -i gfxcapture=hwnd=4242:max_framerate=30,fps=30"),
            ("game monitor fallback", ddagrab::game(&GameCapture { hwnd: 4242, window: false, monitor_idx: 1, out_size: None }, 60, &fallback), "-f lavfi -i ddagrab=output_idx=0:framerate=60:offset_x=100:offset_y=50:video_size=1280x720"),
        ];
        for (name, got, want) in pins {
            assert_eq!(got.map(|a| a.join(" ")), Ok(want.to_string()), "{name}");
        }
        // an element count check: the device name stays one argv element
        let a = ddagrab::input_args(&dev("@v", Some("@a"), None), 60, &gfx).unwrap();
        assert_eq!(a.last().map(String::as_str), Some("video=@v:audio=@a"));
    }

    #[test]
    fn qsv_av1_and_software_presets() {
        assert_eq!(encoder_name(Codec::H264, Encoder::Qsv), "h264_qsv");
        assert_eq!(encoder_name(Codec::Hevc, Encoder::Qsv), "hevc_qsv");
        let q = video_codec_args(Codec::H264, Quality::Balanced, Encoder::Qsv).join(" ");
        assert_eq!(q, "-c:v h264_qsv -global_quality 25 -preset veryfast -pix_fmt nv12");
        let names = [Encoder::Nvenc, Encoder::Amf, Encoder::Qsv, Encoder::Vaapi].map(|e| encoder_name(Codec::Av1, e));
        assert_eq!(names, ["av1_nvenc", "av1_amf", "av1_qsv", "av1_vaapi"]);
        assert_eq!(software_name(Codec::Av1, &|_| true), Some("libsvtav1"));
        let sw = video_codec_args(Codec::Av1, Quality::Balanced, Encoder::Software).join(" ");
        assert_eq!(sw, "-c:v libsvtav1 -crf 34 -preset 8 -pix_fmt yuv420p");
        assert_eq!([Quality::Small, Quality::Balanced, Quality::High].map(|q| quality_value(Codec::Av1, q)), [40, 34, 28]);
    }

    #[test]
    fn software_h264_records_veryfast_and_qsv_downloads_d3d11_frames() {
        let s = Settings { codec: Codec::H264, ..Settings::default() };
        assert!(in_order(&ba(&s, Encoder::Software, false), &["-c:v libx264", "-preset veryfast"]));
        assert!(in_order(&ba(&s, Encoder::Qsv, false), &["-vf hwdownload,format=bgra", "-c:v h264_qsv"]));
        let with = |n| with_software(n, || ba(&s, Encoder::Software, false));
        assert!(!with("libopenh264").iter().any(|x| x == "-preset"));
    }

    /// A real argument list made runnable here: capture devices become generated sources, the input options stay.
    fn on_generated_sources(args: &[String]) -> Vec<String> {
        let mut a: Vec<String> = Vec::new();
        let mut it = args.iter().cloned();
        let mut dshow = false;
        while let Some(x) = it.next() {
            match x.as_str() {
                "dshow" => {
                    dshow = true;
                    a.push("lavfi".into());
                }
                "-rtbufsize" | "-video_size" | "-framerate" | "-vcodec" if dshow => {
                    it.next();
                }
                "-vf" => match it.next() {
                    Some(v) if v.starts_with("hwdownload") => {}
                    v => a.extend([x].into_iter().chain(v)),
                },
                "-i" => {
                    let v = it.next().unwrap_or_default();
                    let video = "testsrc2=size=320x240:rate=30";
                    let v = match v {
                        v if v.starts_with("video=") && v.contains(":audio=") => format!("{video}[out0];sine[out1]"),
                        v if v.starts_with("video=") || v.starts_with("gfxcapture") || v.starts_with("ddagrab") => video.into(),
                        v => v,
                    };
                    a.extend([x, v]);
                    dshow = false;
                }
                _ => a.push(x),
            }
        }
        let out = a.pop().unwrap_or_default();
        a.extend(["-t".into(), "0.3".into(), out]);
        a
    }

    /// `RECORDER_TEST_FFMPEG=/path/to/ffmpeg cargo test real_input_args` (run it with each ffmpeg version that ships).
    #[test]
    fn real_input_args_run_on_the_ffmpeg_under_test() {
        use std::io::Write;
        let Ok(program) = std::env::var("RECORDER_TEST_FFMPEG") else { return };
        let dev = |audio: Option<&str>| Settings { codec: Codec::H264, source: CaptureSource::Device { video: "@v".into(), audio: audio.map(Into::into), fmt: None }, ..Settings::default() };
        for (name, s) in [("game", game(true, None)), ("device with sound", dev(Some("@a"))), ("device with piped sound", dev(None))] {
            let out = std::env::temp_dir().join(format!("input-args-{}-{name}.mp4", std::process::id()));
            let mut args = on_generated_sources(&build_args_on(true, &s, Encoder::Software, true, &out, &InputCaps { gfxcapture: true, ..Default::default() }).unwrap());
            crate::engine::ffmpeg::fit_input_queue(&program, &mut args);
            let mut child = std::process::Command::new(&program)
                .args(&args)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            // one second of silence; ffmpeg may stop reading first
            let _ = child.stdin.take().unwrap().write_all(&vec![0; 48_000 * 8]);
            let done = child.wait_with_output().unwrap();
            let _ = std::fs::remove_file(&out);
            assert!(done.status.success(), "{name}: {}\n{args:?}", String::from_utf8_lossy(&done.stderr));
        }
    }

    #[test]
    fn software_fallback_is_capped_only_while_fps_was_not_chosen() {
        assert_eq!([32, 8, 4, 2, 1].map(software_threads), [8, 4, 2, 1, 1]);
        let auto = Settings { codec: Codec::H264, ..Settings::default() };
        let a = ba(&auto, Encoder::Software, false);
        assert!(a.windows(2).any(|w| w[0] == "-threads" && w[1].parse::<u32>().is_ok_and(|n| (1..=8).contains(&n))), "{a:?}");
        let chosen = Settings { fps_auto: false, ..auto.clone() };
        assert!(!ba(&chosen, Encoder::Software, false).contains(&"-threads".to_string()));
        assert!(!ba(&auto, Encoder::Nvenc, false).contains(&"-threads".to_string()), "a hardware encoder is left alone");
        let hevc = ba(&Settings::default(), Encoder::Software, false);
        assert!(in_order(&hevc, &["-c:v libx265", "-preset superfast"]), "{hevc:?}");
    }

    #[test]
    fn vaapi_converts_on_the_gpu_up_to_1440p() {
        let filter = |size| {
            let s = Settings { codec: Codec::H264, capture_size: size, ..Settings::default() };
            let pipe_in = crate::engine::video_input::pipe::args();
            let a = build_args_with(false, None, &s, Encoder::Vaapi, false, Path::new("out.mp4"), &GFX, Some(pipe_in)).unwrap();
            a[a.iter().position(|x| x == "-vf").unwrap() + 1].clone()
        };
        assert_eq!(filter(Some((1920, 1080))), "hwupload,scale_vaapi=format=nv12");
        assert_eq!(filter(Some((2560, 1440))), "hwupload,scale_vaapi=format=nv12");
        assert_eq!(filter(Some((3840, 2160))), VAAPI_FILTER, "the GPU path is slower there");
        assert_eq!(filter(None), VAAPI_FILTER, "unknown size");
    }

    #[test]
    fn a_smaller_output_size_is_scaled_in_the_video_filter() {
        let f = |windows, vaapi, enc| video_filter(windows, vaapi, false, enc, Some((3840, 2160)), Some((1920, 1080)));
        assert_eq!(f(false, false, Encoder::Software).as_deref(), Some("scale=1920:1080"));
        assert_eq!(f(false, true, Encoder::Vaapi).as_deref(), Some("scale=1920:1080,format=nv12,hwupload"));
        assert_eq!(f(true, false, Encoder::Software).as_deref(), Some("hwdownload,format=bgra,scale=1920:1080"));
        let small = video_filter(false, true, false, Encoder::Vaapi, Some((2560, 1440)), Some((1920, 1080)));
        assert_eq!(small.as_deref(), Some("hwupload,scale_vaapi=w=1920:h=1080:format=nv12"));
    }

    #[test]
    fn qsv_keeps_windows_frames_on_the_gpu_when_the_trial_said_it_can() {
        let zero = Settings { qsv_zero_copy: true, codec: Codec::H264, ..Settings::default() };
        let a = ba(&zero, Encoder::Qsv, false);
        assert!(in_order(&a, &["-vf hwmap=derive_device=qsv,format=qsv,vpp_qsv=format=nv12", "-c:v h264_qsv"]), "{a:?}");
        assert!(!a.iter().any(|x| x == "-pix_fmt"), "{a:?}");
        let plain = ba(&Settings { qsv_zero_copy: false, ..zero.clone() }, Encoder::Qsv, false);
        assert!(in_order(&plain, &["-vf hwdownload,format=bgra", "-pix_fmt nv12"]), "{plain:?}");
        let scaled = ba(&Settings { scale_to: Some((1920, 1080)), ..zero }, Encoder::Qsv, false);
        assert!(in_order(&scaled, &["-vf hwdownload,format=bgra,scale=1920:1080"]), "{scaled:?}");
    }

    /// Pictures the app delivers itself are in system memory on Windows too: no `hwdownload` (ffmpeg refuses it) and
    /// no QSV chain that maps a D3D11 frame.
    #[test]
    fn piped_windows_frames_are_not_treated_as_gpu_frames() {
        for enc in [Encoder::Software, Encoder::Qsv] {
            let s = Settings { qsv_zero_copy: true, audio: AudioSource::None, ..Settings::default() };
            let a = build_args_with(true, None, &s, enc, false, Path::new("o.mp4"), &InputCaps::default(), Some(vec!["-i".into(), "x".into()])).unwrap().join(" ");
            assert!(!a.contains("hwdownload") && !a.contains("hwmap"), "{a}");
            assert!(a.contains("-fps_mode cfr"), "{a}");
        }
    }
}
