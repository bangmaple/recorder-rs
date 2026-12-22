//! Needs ffmpeg and ffprobe on PATH: `cargo test --test workflow_ffmpeg -- --ignored --test-threads=1`.
mod common;

use std::process::Command;
use std::sync::atomic::AtomicBool;

use recorder::editor::export::export_new;
use recorder::editor::probe::probe;
use recorder::engine::ffmpeg::software_encoder;
use recorder::settings::Codec;
use recorder::workflow::shrink::{budget, rate_args};

#[test]
#[ignore = "runs ffmpeg"]
fn shrunk_file_is_under_the_limit() {
    let dir = common::scratch("shrink");
    let src = dir.join("in.mp4");
    let src_s = src.to_string_lossy().into_owned();
    let mut gen = vec!["-f", "lavfi", "-i", "testsrc2=s=1920x1080:r=30:d=20", "-f", "lavfi", "-i", "sine=frequency=440:d=20"];
    gen.extend(common::h264_hq_args());
    gen.extend(["-pix_fmt", "yuv420p", "-c:a", "aac", &src_s]);
    common::ffmpeg(&gen);
    let before = std::fs::read(&src).expect("source");
    assert!(before.len() > 1_000_000, "the fixture must be over the limit: {}", before.len());

    let info = probe(&src).unwrap_or_else(|e| panic!("probe: {e}"));
    let b = budget(&info, 0.0, 1).unwrap_or_else(|e| panic!("budget: {e}")).expect("over the limit");
    let encoder = software_encoder(Codec::H264).unwrap_or_else(|e| panic!("{e}"));
    let args = |part: &std::path::Path| {
        let mut a: Vec<String> = ["-n", "-hide_banner", "-v", "error", "-progress", "pipe:1", "-i"].map(String::from).to_vec();
        a.push(src.to_string_lossy().into_owned());
        a.extend(["-vf".to_string(), format!("scale=-2:{},fps={}", b.height, b.fps)]);
        a.extend(rate_args(&b, encoder));
        a.push(part.to_string_lossy().into_owned());
        a
    };
    let out = export_new(&src, "shared", None, info.duration_s, &args, &mut |_| {}, &AtomicBool::new(false))
        .unwrap_or_else(|e| panic!("encode: {e}"));

    let got = probe(&out).unwrap_or_else(|e| panic!("probe out: {e}"));
    assert!(got.size_bytes <= 1_000_000, "{} bytes from {encoder}", got.size_bytes);
    assert_eq!((got.height, got.acodec.as_deref()), (720, Some("aac")));
    assert!((got.duration_s - 20.0).abs() < 0.5, "duration {}", got.duration_s);
    assert_eq!(std::fs::read(&src).expect("source after"), before, "the original must be untouched");
    // the decoder reads the whole file
    let ok = Command::new("ffmpeg").args(["-v", "error", "-i"]).arg(&out).args(["-f", "null", "-"]).status();
    assert!(ok.is_ok_and(|s| s.success()));
    common::cleanup(&dir);
}
