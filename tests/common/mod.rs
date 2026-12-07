//! Helpers for the editor behavior suite: generated media, export, and signalstats / pixel measurements.
#![allow(dead_code)]
#[cfg(windows)]
pub mod rawpipe;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicBool;

use recorder::editor::adjust::Adjustments;
use recorder::editor::export::export;
use recorder::editor::probe::probe;
use recorder::editor::project::{Clip, EditProject, Output, SubtitleMode};
use recorder::settings::{Codec, Quality};

/// Base path for control-socket test names: the real pipe name on Windows; on Unix a private `0700` directory of this
/// test process (never the user's runtime directory), so a test can append its own suffix as it does for pipe names.
pub fn control_base() -> String {
    #[cfg(windows)]
    {
        recorder::control::pipe::pipe_name().unwrap()
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
        let d = DIR.get_or_init(|| {
            let d = std::env::temp_dir().join(format!("rs-sock-{}", std::process::id()));
            let _ = std::fs::DirBuilder::new().mode(0o700).create(&d);
            std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700)).unwrap();
            d
        });
        d.join("c").to_string_lossy().into_owned()
    }
}

/// `create_dir_all` that cannot be spoiled by a socket bind on another test thread: the control socket is bound under a
/// tightened process umask for an instant (design 8), and a directory created at that moment would come out `0600`.
pub fn mkdirs(d: &Path) {
    assert!(std::fs::create_dir_all(d).is_ok(), "cannot create {d:?}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for a in d.ancestors().take_while(|a| *a != std::env::temp_dir() && a.starts_with(std::env::temp_dir())) {
            let _ = std::fs::set_permissions(a, std::fs::Permissions::from_mode(0o755));
        }
    }
}

/// A scratch directory that deletes itself when dropped, also while a failed assertion unwinds, and then removes the
/// per-process parent `editor-behavior-<pid>` if it is empty (so parallel tests of the same run do not delete each other's).
pub struct Scratch(PathBuf);

impl std::ops::Deref for Scratch {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
        if let Some(parent) = self.0.parent() {
            let _ = std::fs::remove_dir(parent); // fails (and is ignored) while other tests still have a directory in it
        }
    }
}

pub fn scratch(tag: &str) -> Scratch {
    let d = std::env::temp_dir().join(format!("editor-behavior-{}", std::process::id())).join(tag);
    let _ = std::fs::remove_dir_all(&d);
    mkdirs(&d);
    Scratch(d)
}

/// Removes the whole per-process scratch tree (rm may be denied in the shell, so tests do it themselves).
pub fn cleanup(dir: &Path) {
    let _ = std::fs::remove_dir_all(dir);
}

/// Runs ffmpeg, panics with stderr on failure, returns stdout.
pub fn ffmpeg(args: &[&str]) -> Vec<u8> {
    let o = Command::new("ffmpeg")
        .args(["-y", "-hide_banner", "-v", "error"])
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap_or_else(|e| panic!("ffmpeg not found on PATH or failed to start: {e}"));
    assert!(o.status.success(), "ffmpeg {args:?} failed: {}", String::from_utf8_lossy(&o.stderr));
    o.stdout
}

#[derive(Clone, Copy)]
pub struct Spec {
    pub w: u32,
    pub h: u32,
    pub fps: u32,
    pub secs: u32,
    pub audio: bool,
    /// Keyframe interval in frames; `None` = x264 default (250).
    pub gop: Option<u32>,
}

impl Spec {
    pub fn new(w: u32, h: u32, fps: u32, secs: u32) -> Self {
        Spec { w, h, fps, secs, audio: true, gop: Some(fps) }
    }
}

/// `-c:v` arguments for an H.264 encoder this ffmpeg has: `libx264` where built in (the Windows builds), else the
/// BSD `libopenh264` (Fedora's ffmpeg has no x264). Probed once.
pub fn h264_args() -> Vec<&'static str> {
    static HAS_X264: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let x264 = *HAS_X264.get_or_init(|| {
        Command::new("ffmpeg")
            .args(["-hide_banner", "-encoders"])
            .stdin(Stdio::null())
            .output()
            .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("libx264"))
    });
    if x264 { vec!["-c:v", "libx264"] } else { vec!["-c:v", "libopenh264", "-b:v", "2M"] }
}

/// Like `h264_args` for near-lossless fixtures: CRF 10 with libx264, 20 Mbit/s with libopenh264 (which has no CRF).
pub fn h264_hq_args() -> Vec<&'static str> {
    let mut a = h264_args();
    if a[1] == "libx264" {
        a.extend(["-crf", "10"]);
    } else {
        a.extend(["-b:v", "20M"]);
    }
    a
}

/// `testsrc2` video (+ 440 Hz sine) as h264/aac mp4.
pub fn gen(dir: &Path, name: &str, s: Spec) -> PathBuf {
    let out = dir.join(name);
    let v = format!("testsrc2=s={}x{}:r={}:d={}", s.w, s.h, s.fps, s.secs);
    let a = format!("sine=frequency=440:duration={}", s.secs);
    let g = s.gop.map(|g| g.to_string());
    let mut args: Vec<&str> = vec!["-f", "lavfi", "-i", &v];
    if s.audio {
        args.extend(["-f", "lavfi", "-i", &a]);
    }
    args.extend(h264_args());
    args.extend(["-pix_fmt", "yuv420p"]);
    if let Some(g) = &g {
        args.extend(["-g", g]);
    }
    if s.audio {
        args.extend(["-c:a", "aac"]);
    }
    let o = out.to_string_lossy().into_owned();
    args.push(&o);
    ffmpeg(&args);
    out
}

/// Flat mid-gray frames plus temporal noise (`noise=alls=20:allf=t`), near-lossless, so frame std dev measures noise only.
pub fn gen_noisy_gray(dir: &Path, name: &str, w: u32, h: u32, fps: u32, secs: u32) -> PathBuf {
    let out = dir.join(name);
    let v = format!("color=c=gray:s={w}x{h}:r={fps}:d={secs},noise=alls=20:allf=t,format=yuv420p");
    let o = out.to_string_lossy().into_owned();
    let mut args: Vec<&str> = vec!["-f", "lavfi", "-i", &v];
    args.extend(h264_hq_args());
    args.extend(["-pix_fmt", "yuv420p", &o]);
    ffmpeg(&args);
    out
}

/// HEVC, the product default, where this ffmpeg has the `libx265` encoder (the Windows builds); H.264 otherwise (Fedora's
/// ffmpeg has neither libx265 nor a hevc decoder, so an HEVC export could not even be measured).
pub fn default_codec() -> Codec {
    static HAS_X265: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let x265 = *HAS_X265.get_or_init(|| {
        Command::new("ffmpeg")
            .args(["-hide_banner", "-encoders"])
            .stdin(Stdio::null())
            .output()
            .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("libx265"))
    });
    if x265 { Codec::Hevc } else { Codec::H264 }
}

pub fn out_defaults() -> Output {
    Output { fps: None, smooth_fps: false, scale: None, codec: default_codec(), quality: Quality::Balanced, subtitles: SubtitleMode::None }
}

pub fn project(paths: &[&Path], adjust: Adjustments) -> EditProject {
    let clips = paths
        .iter()
        .map(|p| {
            let info = probe(p).unwrap_or_else(|e| panic!("probe {p:?}: {e}"));
            Clip { path: p.to_path_buf(), info, segments: vec![] }
        })
        .collect();
    EditProject { clips, adjust, output: out_defaults() }
}

/// Real `export()` path (real encoder probe); returns the output file.
pub fn run(p: &EditProject) -> PathBuf {
    export(p, &mut |_| {}, &AtomicBool::new(false)).unwrap_or_else(|e| panic!("export: {e}"))
}

/// Pixel-neutral re-encode (scale to the source size), so adjusted and baseline outputs share the same encoder path.
pub fn export_with(src: &Path, adjust: Adjustments) -> PathBuf {
    let mut p = project(&[src], adjust);
    p.output.scale = Some((p.clips[0].info.width, p.clips[0].info.height));
    run(&p)
}

pub fn baseline(src: &Path) -> PathBuf {
    export_with(src, Adjustments::default())
}

#[derive(Debug, Clone, Copy)]
pub struct Stats {
    pub yavg: f64,
    pub ylow: f64,
    pub yhigh: f64,
    pub uavg: f64,
    pub vavg: f64,
    pub satavg: f64,
}

/// `signalstats` of the frame at `t` seconds.
pub fn stats(path: &Path, t: f64) -> Stats {
    let (ts, p) = (format!("{t:.3}"), path.to_string_lossy().into_owned());
    let out = ffmpeg(&["-ss", &ts, "-i", &p, "-frames:v", "1", "-vf", "signalstats,metadata=print:file=-", "-f", "null", "-"]);
    let text = String::from_utf8_lossy(&out);
    let m: HashMap<&str, f64> = text
        .lines()
        .filter_map(|l| l.strip_prefix("lavfi.signalstats.")?.split_once('='))
        .filter_map(|(k, v)| Some((k, v.trim().parse().ok()?)))
        .collect();
    let g = |k: &str| *m.get(k).unwrap_or_else(|| panic!("no {k} in signalstats output for {path:?}: {text}"));
    Stats { yavg: g("YAVG"), ylow: g("YLOW"), yhigh: g("YHIGH"), uavg: g("UAVG"), vavg: g("VAVG"), satavg: g("SATAVG") }
}

/// Raw pixels of the frame at `t` as `pix_fmt`, `bytes_per_px` per pixel.
fn raw_frame(path: &Path, t: f64, pix_fmt: &str) -> Vec<u8> {
    let (ts, p) = (format!("{t:.3}"), path.to_string_lossy().into_owned());
    ffmpeg(&["-ss", &ts, "-i", &p, "-frames:v", "1", "-f", "rawvideo", "-pix_fmt", pix_fmt, "-"])
}

/// Mean (R, G, B), 0-255, of the frame at `t`.
pub fn rgb_means(path: &Path, t: f64) -> (f64, f64, f64) {
    let raw = raw_frame(path, t, "rgb24");
    assert!(!raw.is_empty() && raw.len() % 3 == 0, "bad rgb frame from {path:?}");
    let n = (raw.len() / 3) as f64;
    let mut sum = [0f64; 3];
    for px in raw.chunks_exact(3) {
        for (s, &v) in sum.iter_mut().zip(px) {
            *s += f64::from(v);
        }
    }
    (sum[0] / n, sum[1] / n, sum[2] / n)
}

/// Mean and standard deviation of the luma (gray) plane of the frame at `t`.
pub fn gray_mean_std(path: &Path, t: f64) -> (f64, f64) {
    let raw = raw_frame(path, t, "gray");
    assert!(!raw.is_empty(), "empty gray frame from {path:?}");
    let n = raw.len() as f64;
    let mean = raw.iter().map(|&v| f64::from(v)).sum::<f64>() / n;
    let var = raw.iter().map(|&v| (f64::from(v) - mean).powi(2)).sum::<f64>() / n;
    (mean, var.sqrt())
}

/// PNG bytes of the frame at `t` (full size).
pub fn frame_png(path: &Path, t: f64) -> Vec<u8> {
    let (ts, p) = (format!("{t:.3}"), path.to_string_lossy().into_owned());
    ffmpeg(&["-ss", &ts, "-i", &p, "-frames:v", "1", "-f", "image2pipe", "-c:v", "png", "pipe:1"])
}

/// Like `gray_mean_std`, after scaling the frame to `width` px wide (default bicubic, same as `preview::load_frame`).
pub fn gray_mean_std_scaled(path: &Path, t: f64, width: u32) -> (f64, f64) {
    let (ts, p, vf) = (format!("{t:.3}"), path.to_string_lossy().into_owned(), format!("scale={width}:-2"));
    let raw = ffmpeg(&["-ss", &ts, "-i", &p, "-frames:v", "1", "-vf", &vf, "-f", "rawvideo", "-pix_fmt", "gray", "-"]);
    assert!(!raw.is_empty(), "empty gray frame from {path:?}");
    let n = raw.len() as f64;
    let mean = raw.iter().map(|&v| f64::from(v)).sum::<f64>() / n;
    (mean, (raw.iter().map(|&v| (f64::from(v) - mean).powi(2)).sum::<f64>() / n).sqrt())
}

pub mod ui;

/// Like `gen_noisy_gray`, but the noise is made at a quarter of the resolution and upscaled, so it is spatially correlated
/// (blotchy, camera-like) and keeps its amplitude when the frame is downscaled for a preview.
pub fn gen_blotchy_gray(dir: &Path, name: &str, w: u32, h: u32, fps: u32, secs: u32) -> PathBuf {
    let out = dir.join(name);
    let v = format!("color=c=gray:s={}x{}:r={fps}:d={secs},noise=alls=20:allf=t,scale={w}:{h}:flags=bicubic,format=yuv420p", w / 4, h / 4);
    let o = out.to_string_lossy().into_owned();
    let mut args: Vec<&str> = vec!["-f", "lavfi", "-i", &v];
    args.extend(h264_hq_args());
    args.extend(["-pix_fmt", "yuv420p", &o]);
    ffmpeg(&args);
    out
}

/// `mean_volume` in dB of the audio between `start` and `start + dur` seconds (`-inf` for digital silence).
/// Panics when that span has no audio at all, so a too-short audio track is caught.
pub fn mean_volume_db(path: &Path, start: f64, dur: f64) -> f64 {
    let (ss, t, p) = (format!("{start:.3}"), format!("{dur:.3}"), path.to_string_lossy().into_owned());
    let o = Command::new("ffmpeg")
        .args(["-hide_banner", "-ss", &ss, "-t", &t, "-i", &p, "-vn", "-af", "volumedetect", "-f", "null", "-"])
        .stdin(Stdio::null())
        .output()
        .unwrap_or_else(|e| panic!("ffmpeg not found on PATH or failed to start: {e}"));
    let text = String::from_utf8_lossy(&o.stderr);
    let v = text
        .lines()
        .find_map(|l| l.split_once("mean_volume:").map(|(_, r)| r.trim().trim_end_matches("dB").trim().to_string()))
        .unwrap_or_else(|| panic!("no audio in {path:?} between {start} and {}: {text}", start + dur));
    if v.contains("inf") { f64::NEG_INFINITY } else { v.parse().unwrap_or_else(|_| panic!("cannot parse mean_volume {v:?}")) }
}

/// Mean luma (0-255) of a `w`x`h` rectangle at (`x`, `y`) of the frame at `t`.
pub fn gray_crop_mean(path: &Path, t: f64, w: u32, h: u32, x: u32, y: u32) -> f64 {
    let (ts, p, vf) = (format!("{t:.3}"), path.to_string_lossy().into_owned(), format!("crop={w}:{h}:{x}:{y}"));
    let raw = ffmpeg(&["-ss", &ts, "-i", &p, "-frames:v", "1", "-vf", &vf, "-f", "rawvideo", "-pix_fmt", "gray", "-"]);
    assert!(!raw.is_empty(), "empty crop from {path:?}");
    raw.iter().map(|&v| f64::from(v)).sum::<f64>() / raw.len() as f64
}

/// True when this ffmpeg can encode with `encoder` on this machine (one synthetic frame).
pub fn encoder_usable(encoder: &str) -> bool {
    Command::new("ffmpeg")
        .args(["-hide_banner", "-v", "error", "-f", "lavfi", "-i", "testsrc2=s=640x360:r=1:d=1", "-frames:v", "1", "-c:v", encoder, "-f", "null", "-"])
        .stdin(Stdio::null())
        .output()
        .is_ok_and(|o| o.status.success())
}
