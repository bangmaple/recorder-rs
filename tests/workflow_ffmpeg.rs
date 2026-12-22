//! Needs ffmpeg and ffprobe on PATH: `cargo test --test workflow_ffmpeg -- --ignored --test-threads=1`.
mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use recorder::editor::export::export_new;
use recorder::editor::probe::probe;
use recorder::engine::ffmpeg::software_encoder;
use recorder::settings::Codec;
use recorder::workflow::runner::{Exec, Run};
use recorder::workflow::steps::Steps;
use recorder::workflow::fonts::{fonts_dir, Script};
use recorder::workflow::shrink::{budget, rate_args};
use recorder::workflow::title::{ass, encode_args, intro_lines, output_size, parse_srt, shift_srt, AssStyle, Encode, INTRO_S};
use recorder::workflow::{Captions, Job, Meta, TitleOpts, Verdict};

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

/// Runs the title encode on `src` the way the executor does: ASS files and fonts in `job`, output beside the source.
fn title_encode(src: &Path, job: &Path, srt: Option<&str>, burned: bool) -> PathBuf {
    let info = probe(src).unwrap_or_else(|e| panic!("probe: {e}"));
    let b = budget(&info, INTRO_S, 10).unwrap_or_else(|e| panic!("budget: {e}"));
    let size = output_size(&info, b);
    let fonts_path = job.join("fonts");
    let fonts = fonts_dir(&[Script::Latin, Script::Thai], &fonts_path).unwrap_or_else(|e| panic!("{e}"));
    let write = |name: &str, text: String| {
        let p = job.join(name);
        std::fs::write(&p, text).expect("write");
        p
    };
    let meta = Meta { ticket: "AB-1 {x}\\N ทด".into(), build: "7".into(), verdict: Some(Verdict::Pass), note: String::new() };
    let card = [(0.0, INTRO_S, intro_lines(&meta).join("\n"))];
    let intro = write("intro.ass", ass(size, &card, &fonts, "en", AssStyle::Intro));
    let captions = srt.filter(|_| burned).map(|s| write("captions.ass", ass(size, &parse_srt(s), &fonts, "en", AssStyle::Caption)));
    let soft = srt.filter(|_| !burned).map(|s| write("soft.srt", shift_srt(s, INTRO_S)));
    let encoder = software_encoder(Codec::H264).unwrap_or_else(|e| panic!("{e}"));
    let args = |part: &Path| {
        let e = Encode {
            source: src,
            info: &info,
            budget: b,
            intro_ass: Some(&intro),
            caption_ass: captions.as_deref(),
            soft_srt: soft.as_deref(),
            fonts_dir: &fonts_path,
            encoder,
        };
        encode_args(&e, part)
    };
    export_new(src, "shared", None, info.duration_s + INTRO_S, &args, &mut |_| {}, &AtomicBool::new(false))
        .unwrap_or_else(|e| panic!("encode: {e}"))
}

/// Brightest luma of the frame at `at` seconds.
fn brightest(video: &Path, at: f64) -> u8 {
    let out = common::ffmpeg(&["-ss", &at.to_string(), "-i", &video.to_string_lossy(), "-frames:v", "1", "-pix_fmt", "gray", "-f", "rawvideo", "-"]);
    out.into_iter().max().unwrap_or(0)
}

fn black_source(path: &Path, audio: bool) {
    let p = path.to_string_lossy().into_owned();
    let mut gen = vec!["-f", "lavfi", "-i", "color=c=black:s=1280x720:r=30:d=1"];
    if audio {
        gen.extend(["-f", "lavfi", "-i", "sine=frequency=440:d=1", "-c:a", "aac"]);
    }
    gen.extend(common::h264_args());
    gen.extend(["-pix_fmt", "yuv420p", &p]);
    common::ffmpeg(&gen);
}

const CUE: &str = "1\n00:00:00,000 --> 00:00:01,000\nHELLO CAPTION\n";

#[test]
#[ignore = "runs ffmpeg"]
fn shared_file_is_intro_plus_source() {
    let dir = common::scratch("title");
    let src = dir.join("in.mp4");
    black_source(&src, true);
    let before = std::fs::read(&src).expect("source");
    let out = title_encode(&src, &dir, Some(CUE), false);
    let got = probe(&out).unwrap_or_else(|e| panic!("probe out: {e}"));
    assert!((got.duration_s - 4.0).abs() < 0.3, "duration {}", got.duration_s);
    assert!(got.size_bytes <= 10_000_000, "{}", got.size_bytes);
    assert_eq!((got.width, got.height, got.acodec.as_deref()), (1280, 720, Some("aac")));
    assert!(brightest(&out, 1.0) > 200, "the card has no text");
    assert!(brightest(&out, 3.5) < 60, "selectable captions must not be burned in");
    let srt = common::ffmpeg(&["-i", &out.to_string_lossy(), "-map", "0:s:0", "-f", "srt", "-"]);
    let cues = parse_srt(&String::from_utf8_lossy(&srt));
    assert!((cues[0].0 - 3.0).abs() < 0.1, "{cues:?}");
    assert_eq!(std::fs::read(&src).expect("source after"), before, "the original must be untouched");
    common::cleanup(&dir);
}

#[test]
#[ignore = "runs ffmpeg"]
fn awkward_folder_name_encodes() {
    let dir = common::scratch("awkward");
    let name = if cfg!(windows) { "a'b c,[d] ทด" } else { "a'b:c,[d] ทด" };
    let folder = dir.join(name);
    std::fs::create_dir_all(&folder).expect("folder");
    let src = folder.join("in.mp4");
    black_source(&src, false);
    let out = title_encode(&src, &folder, Some(CUE), true);
    let got = probe(&out).unwrap_or_else(|e| panic!("probe out: {e}"));
    assert!((got.duration_s - 4.0).abs() < 0.3, "duration {}", got.duration_s);
    assert_eq!(got.acodec, None);
    assert!(brightest(&out, 3.5) > 200, "no burned caption");
    common::cleanup(&dir);
}

/// The executor itself: one pass with a card and burned captions under a limit, then the sidecar beside the output.
#[test]
#[ignore = "runs ffmpeg"]
fn executor_encodes_a_card_captions_and_limit() {
    let dir = common::scratch("executor");
    let src = dir.join("in.mp4");
    let src_s = src.to_string_lossy().into_owned();
    let mut gen = vec!["-f", "lavfi", "-i", "testsrc2=s=1280x720:r=30:d=4", "-f", "lavfi", "-i", "sine=frequency=440:d=4"];
    gen.extend(common::h264_hq_args());
    gen.extend(["-pix_fmt", "yuv420p", "-c:a", "aac", &src_s]);
    common::ffmpeg(&gen);
    let srt = dir.join("in.srt");
    std::fs::write(&srt, "1\n00:00:01,000 --> 00:00:02,000\nhello\n").expect("srt");

    let steps = Steps::new(Arc::new(recorder::transcript::Real), None);
    let run = Run {
        source: src.clone(),
        media: src.clone(),
        srt: Some(srt),
        meta: Meta { ticket: "AB-1".into(), ..Meta::default() },
        notes: Vec::new(),
        confirmed: true,
    };
    let job = Job::Encode { limit_mb: Some(1), title: Some(TitleOpts { intro: true, captions: Captions::Burned }) };
    let run = steps.exec(&job, run, &AtomicBool::new(false), &mut |_| {}).unwrap_or_else(|e| panic!("{e}"));

    assert_eq!(run.media, dir.join("in_shared.mp4"));
    let got = probe(&run.media).unwrap_or_else(|e| panic!("probe out: {e}"));
    assert!(got.size_bytes <= 1_000_000, "{} bytes", got.size_bytes);
    assert!((got.duration_s - 4.0 - INTRO_S).abs() < 0.5, "duration {}", got.duration_s);
    assert_eq!(run.srt, Some(dir.join("in_shared.srt")));
    assert!(std::fs::read_to_string(dir.join("in_shared.srt")).expect("sidecar").contains("00:00:04,000"));
    common::cleanup(&dir);
}
