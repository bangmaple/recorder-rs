//! Real ffmpeg (M-6 support): three testsrc2 + sine parts joined by `concat -c copy`. Run by hand only.
mod common;

use recorder::engine::segments::{join_parts, part_path};
use std::path::Path;
use std::process::Command;

fn ffmpeg(args: &[&str]) -> bool {
    Command::new("ffmpeg").args(args).status().is_ok_and(|s| s.success())
}

fn duration(p: &Path) -> f64 {
    let o = Command::new("ffprobe").args(["-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0"]).arg(p).output().unwrap();
    String::from_utf8_lossy(&o.stdout).trim().parse().unwrap()
}

#[test]
#[ignore]
fn pause_real_concat_three_parts() {
    let d = std::env::temp_dir().join(format!("pause-real-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    let base = d.join("rec.mp4");
    let parts: Vec<_> = (1..=3).map(|k| part_path(&base, k)).collect();
    for (k, p) in parts.iter().enumerate() {
        let secs = (k + 2).to_string();
        let mut args = vec!["-y", "-hide_banner", "-f", "lavfi", "-i", "testsrc2=size=320x240:rate=30", "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000", "-t", &secs];
        args.extend(common::h264_args());
        args.extend(["-c:a", "aac", "-movflags", "+frag_keyframe+empty_moov+default_base_moof", p.to_str().unwrap()]);
        assert!(ffmpeg(&args));
    }
    let sum: f64 = parts.iter().map(|p| duration(p)).sum();
    join_parts(&parts, &|l, o, n| recorder::engine::ffmpeg::concat(l, o, n), &recorder::engine::segments::probe_facts).unwrap();
    let got = duration(&base);
    println!("joined {got:.3} s, parts sum {sum:.3} s");
    assert!((got - sum).abs() <= 0.1, "joined {got} vs {sum}");
    assert!(!parts[1].exists() && !parts[2].exists());
    let _ = std::fs::remove_dir_all(&d);
}
