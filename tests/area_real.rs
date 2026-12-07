//! Real gfxcapture of a 640×360 area on the first monitor (needs ffmpeg 8+ with gfxcapture and a desktop session).
#![cfg(windows)] // gfxcapture is the Windows Graphics Capture filter
mod common;

use recorder::capture::{area, RectPx};
use recorder::engine::ffmpeg_args::{input_args, InputCaps};
use recorder::engine::CaptureSource;
use std::process::Command;

#[test]
#[ignore = "runs real ffmpeg gfxcapture on the desktop"]
fn area_real_gfxcapture_fps_after_source() {
    let m = area::monitors().into_iter().next().expect("a monitor");
    let r = area::normalize((m.rect.x, m.rect.y), (m.rect.x + 640, m.rect.y + 360), m.rect).expect("area");
    assert_eq!(r, RectPx { x: m.rect.x, y: m.rect.y, w: 640, h: 360 });
    let src = CaptureSource::Area { hmonitor: m.handle, crop: area::crop_for(m.rect, r) };
    let dir = std::env::temp_dir().join(format!("area-real-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join("a.mp4");
    let mut args = input_args(&src, 30, &InputCaps { gfxcapture: true, window_on_primary: None }).unwrap();
    args.extend(["-t", "3", "-vf", "hwdownload,format=bgra"].map(String::from));
    args.extend(common::h264_args().into_iter().map(String::from));
    args.extend(["-pix_fmt", "yuv420p", "-y"].map(String::from));
    let ok = Command::new("ffmpeg").args(["-hide_banner", "-loglevel", "error"]).args(&args).arg(&out).status().unwrap().success();
    let probe = Command::new("ffprobe")
        .args(["-v", "error", "-show_entries", "stream=width,height:format=duration", "-of", "csv=p=0"])
        .arg(&out)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&probe.stdout).to_string();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(ok, "ffmpeg failed");
    eprintln!("ffprobe: {text}");
    assert!(text.contains("640,360"), "{text}");
    let d: f64 = text.lines().last().unwrap().trim().parse().unwrap();
    assert!((d - 3.0).abs() <= 0.15, "duration {d}");
}
