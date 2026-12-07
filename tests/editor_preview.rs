//! Needs ffmpeg on PATH: `cargo test --test editor_preview -- --ignored --test-threads=1 --nocapture`.
mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use recorder::editor::adjust::Adjustments;
use recorder::editor::preview::{load_frame, mean_luma, render};

fn scratch(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("editor_preview_it_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    assert!(std::fs::create_dir_all(&d).is_ok());
    d
}

fn make_4k(dir: &Path) -> PathBuf {
    let out = dir.join("in4k.mp4");
    let status = Command::new("ffmpeg")
        .args(["-y", "-hide_banner", "-v", "error", "-f", "lavfi", "-i", "testsrc2=s=3840x2160:r=10:d=3"])
        .args(common::h264_args())
        .args(["-pix_fmt", "yuv420p"])
        .arg(&out)
        .status();
    match status {
        Ok(s) => assert!(s.success(), "ffmpeg failed generating 4K clip"),
        Err(e) => panic!("ffmpeg not found on PATH or failed to start: {e}"),
    }
    out
}

#[test]
#[ignore = "runs ffmpeg"]
fn load_and_render() {
    let dir = scratch("lr");
    let src = make_4k(&dir);
    let cache = load_frame(&src, 1.0, 960).unwrap_or_else(|e| panic!("load_frame: {e}"));
    assert!(cache.png.starts_with(&[0x89, b'P', b'N', b'G']));
    assert_eq!(cache.width, 960);

    let neutral = render(&cache, &Adjustments::default()).unwrap_or_else(|e| panic!("neutral: {e}"));
    let base = mean_luma(&neutral).unwrap_or_else(|e| panic!("luma: {e}"));
    let bright = render(&cache, &Adjustments { brightness: 50, ..Adjustments::default() }).unwrap_or_else(|e| panic!("bright: {e}"));
    let lifted = mean_luma(&bright).unwrap_or_else(|e| panic!("luma: {e}"));
    assert!(lifted > base + 5.0, "brightness 50: {lifted} vs neutral {base}");

    let desat = render(&cache, &Adjustments { saturation: -100, ..Adjustments::default() }).unwrap_or_else(|e| panic!("desat: {e}"));
    assert!(desat.starts_with(&[0x89, b'P', b'N', b'G']));
    assert_ne!(desat, neutral);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "runs ffmpeg"]
fn preview_latency_median_under_400ms() {
    let dir = scratch("lat");
    let src = make_4k(&dir);
    let cache = load_frame(&src, 1.0, 960).unwrap_or_else(|e| panic!("load_frame: {e}"));
    let mut times = Vec::new();
    for i in 0..20 {
        let adj = Adjustments { exposure: -50 + i * 5, noise_reduction: 50, sharpness: 50, ..Adjustments::default() };
        let t = Instant::now();
        let r = render(&cache, &adj);
        times.push(t.elapsed());
        assert!(r.is_ok(), "render {i}: {:?}", r.err());
    }
    times.sort();
    let median = times[times.len() / 2];
    println!("preview latency: median {median:?} min {:?} max {:?}", times[0], times[times.len() - 1]);
    assert!(median.as_millis() < 400, "median {median:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "runs ffmpeg"]
fn seek_beyond_clip_end_is_an_error() {
    let dir = scratch("past_end");
    let src = make_4k(&dir);
    let e = load_frame(&src, 100.0, 960).err().unwrap_or_else(|| panic!("expected an error for -ss past the end"));
    assert!(e.contains("no frame at"), "{e}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "runs ffmpeg"]
fn narrow_source_is_not_upscaled() {
    let dir = scratch("narrow");
    let src = dir.join("small.mp4");
    let ok = Command::new("ffmpeg")
        .args(["-y", "-hide_banner", "-v", "error", "-f", "lavfi", "-i", "testsrc2=s=320x180:r=10:d=1"])
        .args(common::h264_args())
        .args(["-pix_fmt", "yuv420p"])
        .arg(&src)
        .status()
        .is_ok_and(|s| s.success());
    assert!(ok, "ffmpeg failed generating the clip");
    let cache = load_frame(&src, 0.2, 960).unwrap_or_else(|e| panic!("load_frame: {e}"));
    assert_eq!(cache.width, 320, "cache width is the real width, not the requested one");
    // The chain must see 320 (definition's matrix size depends on it) and still render.
    let out = render(&cache, &Adjustments { definition: 50, noise_reduction: 50, ..Adjustments::default() });
    assert!(out.is_ok(), "{:?}", out.err());
    // A wider source is still reduced to the requested width.
    let big = make_4k(&dir);
    assert_eq!(load_frame(&big, 0.2, 960).map(|c| c.width), Ok(960));
    let _ = std::fs::remove_dir_all(&dir);
}
