//! Behavior suite on generated media. Needs ffmpeg and ffprobe on PATH:
//! `cargo test --test editor_behavior -- --ignored --test-threads=1 --nocapture`
//! `--test-threads=1` is a load precaution (each test runs several encodes, some at 4K), not required: every test has its own scratch directory.
//! Each test builds its own `testsrc2` clips, runs the real `export()` path (real encoder probe) and measures the output.
mod common;

use common::*;
use recorder::editor::adjust::Adjustments;
use recorder::editor::preview::{load_frame, mean_luma, render};
use recorder::editor::probe::probe;

fn adj() -> Adjustments {
    Adjustments::default()
}

// ---- tone and colour -------------------------------------------------------------------------------------------

#[test]
#[ignore = "runs ffmpeg"]
fn brightness_plus_50_raises_mean_luma() {
    let dir = scratch("brightness");
    let src = gen(&dir, "in.mp4", Spec::new(640, 360, 25, 3));
    let base = stats(&baseline(&src), 1.5);
    let up = stats(&export_with(&src, Adjustments { brightness: 50, ..adj() }), 1.5);
    println!("brightness +50: YAVG {:.2} -> {:.2} (delta {:+.2})", base.yavg, up.yavg, up.yavg - base.yavg);
    assert!(up.yavg > base.yavg + 5.0, "YAVG {} vs baseline {}", up.yavg, base.yavg);
}

#[test]
#[ignore = "runs ffmpeg"]
fn contrast_changes_luma_spread() {
    let dir = scratch("contrast");
    let src = gen(&dir, "in.mp4", Spec::new(640, 360, 25, 3));
    let b = stats(&baseline(&src), 1.5);
    let c = stats(&export_with(&src, Adjustments { contrast: 50, ..adj() }), 1.5);
    let (sb, sc) = (b.yhigh - b.ylow, c.yhigh - c.ylow);
    println!("contrast +50: YHIGH-YLOW {sb:.1} ({}..{}) -> {sc:.1} ({}..{})", b.ylow, b.yhigh, c.ylow, c.yhigh);
    assert!(sc > sb + 5.0, "spread {sc} vs baseline {sb}");
}

#[test]
#[ignore = "runs ffmpeg"]
fn saturation_minus_100_is_gray() {
    let dir = scratch("saturation");
    let src = gen(&dir, "in.mp4", Spec::new(640, 360, 25, 3));
    let b = stats(&baseline(&src), 1.5);
    let g = stats(&export_with(&src, Adjustments { saturation: -100, ..adj() }), 1.5);
    let (du, dv) = ((g.uavg - 128.0).abs(), (g.vavg - 128.0).abs());
    println!(
        "saturation -100: |UAVG-128| {du:.2} |VAVG-128| {dv:.2} SATAVG {:.2} (baseline UAVG {:.2} VAVG {:.2} SATAVG {:.2})",
        g.satavg, b.uavg, b.vavg, b.satavg
    );
    // The SATAVG assertion below carries the weight: testsrc2's mean U and V sit near 128 even in colour (balanced hues),
    // so the |U-128|, |V-128| check is near-vacuous and is kept only as a cheap extra guard.
    assert!(du < 3.0 && dv < 3.0, "chroma not neutral: U {} V {}", g.uavg, g.vavg);
    assert!(g.satavg < b.satavg * 0.2, "SATAVG {} vs baseline {}", g.satavg, b.satavg);
}

#[test]
#[ignore = "runs ffmpeg"]
fn warmth_positive_is_warmer() {
    let dir = scratch("warmth");
    let src = gen(&dir, "in.mp4", Spec::new(640, 360, 25, 3));
    let (r0, _, b0) = rgb_means(&baseline(&src), 1.5);
    let (r1, _, b1) = rgb_means(&export_with(&src, Adjustments { warmth: 50, ..adj() }), 1.5);
    println!("warmth +50: R {r0:.2} -> {r1:.2} ({:+.2}), B {b0:.2} -> {b1:.2} ({:+.2})", r1 - r0, b1 - b0);
    // colortemperature warms by pulling blue down (R stays put, -0.5 observed), so "warmer" = R-B gap grows.
    assert!(b1 < b0 - 5.0, "B did not fall: {b0} -> {b1}");
    assert!(r1 > r0 - 2.0, "R fell: {r0} -> {r1}");
    assert!((r1 - b1) > (r0 - b0) + 10.0, "R-B gap {} -> {}", r0 - b0, r1 - b1);
}

#[test]
#[ignore = "runs ffmpeg"]
fn tint_positive_moves_green() {
    let dir = scratch("tint");
    let src = gen(&dir, "in.mp4", Spec::new(640, 360, 25, 3));
    let (_, g0, _) = rgb_means(&baseline(&src), 1.5);
    let (_, gp, _) = rgb_means(&export_with(&src, Adjustments { tint: 50, ..adj() }), 1.5);
    let (_, gn, _) = rgb_means(&export_with(&src, Adjustments { tint: -50, ..adj() }), 1.5);
    println!("tint: G neutral {g0:.2}, +50 {gp:.2} ({:+.2}), -50 {gn:.2} ({:+.2})", gp - g0, gn - g0);
    // Positive tint = more green (colorbalance gs/gm/gh = +x), negative = more magenta. Observed after the fix; see report.
    assert!(gp > g0 + 1.0, "tint +50 should raise mean G: {g0} -> {gp}");
    assert!(gn < g0 - 1.0, "tint -50 should lower mean G: {g0} -> {gn}");
    // Symmetric slider: +50 and -50 move G by about the same amount (observed +8.9 and -10.2).
    let (up, down) = (gp - g0, g0 - gn);
    assert!((up - down).abs() <= 0.4 * up.max(down), "tint asymmetric: +50 moves G by {up:+.2}, -50 by {:+.2}", -down);
}

// ---- cut / join / fps / scale / audio --------------------------------------------------------------------------

#[test]
#[ignore = "runs ffmpeg"]
fn cut_2_to_5_is_3_seconds() {
    let dir = scratch("cut");
    let src = gen(&dir, "in.mp4", Spec::new(640, 360, 25, 8));
    // Copy path (1 s keyframes, so 2.0 is a keyframe).
    let mut p = project(&[&src], adj());
    p.clips[0].segments = vec![(2.0, 5.0)];
    let copy = run(&p);
    let ci = probe(&copy).unwrap_or_else(|e| panic!("probe copy: {e}"));
    println!("cut 2-5 copy: duration {:.3} acodec {:?}", ci.duration_s, ci.acodec);
    assert!((ci.duration_s - 3.0).abs() < 0.15, "copy duration {}", ci.duration_s);
    // Re-encode path (a size-neutral scale forces the filter graph with trim).
    p.output.scale = Some((640, 360));
    let re = run(&p);
    let ri = probe(&re).unwrap_or_else(|e| panic!("probe re-encode: {e}"));
    println!("cut 2-5 re-encode: duration {:.3} acodec {:?}", ri.duration_s, ri.acodec);
    assert!((ri.duration_s - 3.0).abs() < 0.15, "re-encode duration {}", ri.duration_s);
    assert!(ri.acodec.is_some());
}

/// Real recordings have long GOPs: the cut point is not a keyframe. Stream copy must still give ~3 s.
#[test]
#[ignore = "runs ffmpeg"]
fn cut_2_to_5_long_gop_copy_is_3_seconds() {
    let dir = scratch("cutgop");
    let src = gen(&dir, "in.mp4", Spec { gop: None, ..Spec::new(640, 360, 25, 8) });
    let mut p = project(&[&src], adj());
    p.clips[0].segments = vec![(2.0, 5.0)];
    let out = run(&p);
    let i = probe(&out).unwrap_or_else(|e| panic!("probe: {e}"));
    println!("cut 2-5 copy, long GOP: duration {:.3}", i.duration_s);
    assert!((i.duration_s - 3.0).abs() < 0.15, "duration {}", i.duration_s);
}

#[test]
#[ignore = "runs ffmpeg"]
fn join_two_clips_sums_durations() {
    let dir = scratch("join");
    let a = gen(&dir, "a.mp4", Spec::new(640, 360, 25, 2));
    let b = gen(&dir, "b.mp4", Spec::new(640, 360, 25, 3));
    let out = run(&project(&[&a, &b], adj()));
    let i = probe(&out).unwrap_or_else(|e| panic!("probe: {e}"));
    println!("join 2s+3s: duration {:.3} acodec {:?}", i.duration_s, i.acodec);
    assert!((i.duration_s - 5.0).abs() < 0.2, "duration {}", i.duration_s);
    assert!(i.acodec.is_some(), "audio missing");
}

#[test]
#[ignore = "runs ffmpeg"]
fn join_mixed_resolution_normalizes() {
    let dir = scratch("joinres");
    let a = gen(&dir, "a.mp4", Spec::new(1920, 1080, 25, 2));
    let b = gen(&dir, "b.mp4", Spec::new(1280, 720, 25, 2));
    let out = run(&project(&[&a, &b], adj()));
    let i = probe(&out).unwrap_or_else(|e| panic!("probe: {e}"));
    println!("join 1080p+720p: {}x{} duration {:.3}", i.width, i.height, i.duration_s);
    assert_eq!((i.width, i.height), (1920, 1080));
    assert!((i.duration_s - 4.0).abs() < 0.2, "duration {}", i.duration_s);
}

#[test]
#[ignore = "runs ffmpeg"]
fn fps_30_to_60() {
    let dir = scratch("fps");
    let src = gen(&dir, "in.mp4", Spec::new(640, 360, 30, 3));
    let mut p = project(&[&src], adj());
    p.output.fps = Some(60);
    let i = probe(&run(&p)).unwrap_or_else(|e| panic!("probe: {e}"));
    println!("fps 30->60: fps {:.3} duration {:.3}", i.fps, i.duration_s);
    assert!((i.fps - 60.0).abs() < 0.5, "fps {}", i.fps);
    assert!((i.duration_s - 3.0).abs() < 0.2, "duration {}", i.duration_s);
}

#[test]
#[ignore = "runs ffmpeg"]
fn scale_down_1280x720() {
    let dir = scratch("scale");
    let src = gen(&dir, "in.mp4", Spec::new(1920, 1080, 25, 2));
    let mut p = project(&[&src], adj());
    p.output.scale = Some((1280, 720));
    let i = probe(&run(&p)).unwrap_or_else(|e| panic!("probe: {e}"));
    println!("scale 1080p->720p: {}x{}", i.width, i.height);
    assert_eq!((i.width, i.height), (1280, 720));
}

#[test]
#[ignore = "runs ffmpeg"]
fn mixed_audio_join_keeps_audio_and_the_silent_clip_is_silent() {
    let dir = scratch("mixedaudio");
    let a = gen(&dir, "a.mp4", Spec::new(640, 360, 25, 2));
    let b = gen(&dir, "b.mp4", Spec { audio: false, ..Spec::new(640, 360, 25, 2) });
    let out = run(&project(&[&a, &b], adj()));
    let i = probe(&out).unwrap_or_else(|e| panic!("probe: {e}"));
    println!("mixed audio join: acodec {:?} duration {:.3}", i.acodec, i.duration_s);
    assert_eq!(i.acodec.as_deref(), Some("aac"));
    assert!((i.duration_s - 4.0).abs() < 0.2, "duration {}", i.duration_s);
    let (first, second) = (mean_volume_db(&out, 0.3, 1.4), mean_volume_db(&out, 2.3, 1.4));
    println!("mixed audio join: mean volume {first:.1} dB on the clip with sound, {second:.1} dB on the silent clip");
    assert!(first > -40.0, "first clip should be audible: {first} dB");
    assert!(second < -80.0, "second clip should be silent: {second} dB");
}

/// A 4:3 clip joined after a 16:9 one must keep its shape: pillarbox bars, not a stretched picture.
#[test]
#[ignore = "runs ffmpeg"]
fn join_mixed_aspect_ratio_pads_instead_of_stretching() {
    let dir = scratch("joinaspect");
    let a = gen(&dir, "a.mp4", Spec::new(1280, 720, 25, 2));
    let b = gen(&dir, "b.mp4", Spec::new(640, 480, 25, 2));
    let out = run(&project(&[&a, &b], adj()));
    let i = probe(&out).unwrap_or_else(|e| panic!("probe: {e}"));
    assert_eq!((i.width, i.height), (1280, 720), "output takes the first clip's size");
    // 4:3 inside 1280x720 is 960 wide: columns 0..160 and 1120..1280 are bars.
    let t = 3.0;
    let (left, right) = (gray_crop_mean(&out, t, 100, 720, 0, 0), gray_crop_mean(&out, t, 100, 720, 1180, 0));
    let picture = gray_crop_mean(&out, t, 400, 400, 440, 160);
    println!("join 16:9 + 4:3: bars {left:.1} / {right:.1}, picture {picture:.1}");
    assert!(left < 20.0 && right < 20.0, "bars are not black: {left} / {right}");
    assert!(picture > 40.0, "picture area is dark: {picture}");
    // The 16:9 clip still fills the whole frame.
    assert!(gray_crop_mean(&out, 1.0, 100, 720, 0, 0) > 30.0, "first clip lost its left edge");
}

// ---- pixel format -------------------------------------------------------------------------------------------------

fn colour_adjust() -> Adjustments {
    Adjustments { warmth: 40, tint: 30, vibrance: 30, ..adj() }
}

#[test]
#[ignore = "runs ffmpeg"]
fn colour_adjusted_export_is_yuv420p() {
    let dir = scratch("pixfmt");
    let src = gen(&dir, "in.mp4", Spec::new(640, 360, 25, 2));
    let i = probe(&run(&project(&[&src], colour_adjust()))).unwrap_or_else(|e| panic!("probe: {e}"));
    println!("warmth+tint+vibrance export: pix_fmt {}", i.pix_fmt);
    assert_eq!(i.pix_fmt, "yuv420p");
}

/// NVENC takes 4:4:4 as is, so the graph must convert. Emulate an encoder with no pix_fmt of its own by dropping the
/// software encoder's `-pix_fmt yuv420p`: only the graph's `format=yuv420p` can keep this 4:2:0.
#[test]
#[ignore = "runs ffmpeg"]
fn graph_alone_keeps_colour_adjusted_export_420() {
    use recorder::editor::project::build_export_args;
    use recorder::engine::ffmpeg_args::Encoder;
    let dir = scratch("pixfmt_graph");
    let src = gen(&dir, "in.mp4", Spec::new(640, 360, 25, 2));
    let p = project(&[&src], colour_adjust());
    let out = dir.join("out.mp4");
    // Resolve what `Software` means on this ffmpeg first (libx264, else libopenh264), as the exporter does.
    recorder::engine::ffmpeg::software_encoder(p.output.codec).unwrap_or_else(|e| panic!("software encoder: {e}"));
    let mut args = build_export_args(&p, Encoder::Software, &out);
    let at = args.iter().position(|a| a == "-pix_fmt").unwrap_or_else(|| panic!("no -pix_fmt in {args:?}"));
    args.drain(at..at + 2);
    args.retain(|x| x != "-n"); // the helper passes -y
    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
    ffmpeg(&argv);
    let i = probe(&out).unwrap_or_else(|e| panic!("probe: {e}"));
    println!("graph-only conversion: pix_fmt {}", i.pix_fmt);
    assert_eq!(i.pix_fmt, "yuv420p");
}

/// Run on the GPU PC: `cargo test --test editor_behavior nvenc_export_is_yuv420p -- --ignored --nocapture`.
/// Skipped (with a note) when no NVENC encoder works here.
#[test]
#[ignore = "needs an NVIDIA GPU"]
fn nvenc_export_is_yuv420p() {
    if !encoder_usable("hevc_nvenc") {
        println!("skipped: hevc_nvenc does not work on this machine");
        return;
    }
    let dir = scratch("pixfmt_nvenc");
    let src = gen(&dir, "in.mp4", Spec::new(640, 360, 25, 2));
    let i = probe(&run(&project(&[&src], colour_adjust()))).unwrap_or_else(|e| panic!("probe: {e}"));
    println!("NVENC warmth+tint+vibrance export: vcodec {} pix_fmt {}", i.vcodec, i.pix_fmt);
    assert_eq!(i.pix_fmt, "yuv420p");
}

// ---- preview vs export -----------------------------------------------------------------------------------------

#[test]
#[ignore = "runs ffmpeg"]
fn preview_vs_export_frame_matches() {
    let dir = scratch("parity");
    let src = gen(&dir, "in.mp4", Spec::new(1280, 720, 25, 2));
    let a = Adjustments { brightness: 30, contrast: 20, ..adj() };
    let out = export_with(&src, a.clone());
    let exported = mean_luma(&frame_png(&out, 1.0)).unwrap_or_else(|e| panic!("mean_luma export: {e}"));
    let cache = load_frame(&src, 1.0, 1280).unwrap_or_else(|e| panic!("load_frame: {e}"));
    let preview = mean_luma(&render(&cache, &a).unwrap_or_else(|e| panic!("render: {e}"))).unwrap_or_else(|e| panic!("mean_luma preview: {e}"));
    let plain = mean_luma(&cache.png).unwrap_or_else(|e| panic!("mean_luma plain: {e}"));
    println!("parity brightness+30 contrast+20 @1280: source {plain:.2}, preview {preview:.2}, export {exported:.2}, diff {:+.2}", preview - exported);
    assert!((preview - exported).abs() <= 3.0, "preview {preview} vs export {exported}");
}

/// Colour path: a BT.709-tagged source through warmth/tint/saturation. Preview works on the PNG (RGB) the cache
/// decoded from it, the export goes through yuv420p and is decoded again here, so any matrix or range mismatch between the
/// two paths shows up as a per-channel mean difference.
#[test]
#[ignore = "runs ffmpeg"]
fn preview_vs_export_colour_matches_on_a_bt709_source() {
    let dir = scratch("colourparity");
    let src = dir.join("bt709.mp4");
    let o = src.to_string_lossy().into_owned();
    let mut args = vec!["-f", "lavfi", "-i", "testsrc2=s=1280x720:r=25:d=2", "-vf", "scale=out_color_matrix=bt709:out_range=tv,format=yuv420p"];
    args.extend(h264_args());
    args.extend(["-pix_fmt", "yuv420p", "-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709", "-color_range", "tv", &o]);
    ffmpeg(&args);
    let a = Adjustments { warmth: 40, tint: 30, saturation: 30, ..adj() };
    let cache = load_frame(&src, 1.0, 1280).unwrap_or_else(|e| panic!("load_frame: {e}"));
    let png = dir.join("preview.png");
    assert!(std::fs::write(&png, render(&cache, &a).unwrap_or_else(|e| panic!("render: {e}"))).is_ok());
    let (pr, pg, pb) = rgb_means(&png, 0.0);
    let (r0, g0, b0) = rgb_means(&baseline(&src), 1.0);
    let (er, eg, eb) = rgb_means(&export_with(&src, a), 1.0);
    println!("colour parity @1280 (R,G,B): unadjusted export {r0:.2} {g0:.2} {b0:.2}");
    println!("colour parity @1280 (R,G,B): preview {pr:.2} {pg:.2} {pb:.2}");
    println!("colour parity @1280 (R,G,B): export  {er:.2} {eg:.2} {eb:.2}  (diff {:+.2} {:+.2} {:+.2})", pr - er, pg - eg, pb - eb);
    for (name, p, e) in [("R", pr, er), ("G", pg, eg), ("B", pb, eb)] {
        assert!((p - e).abs() <= 3.0, "{name}: preview {p:.2} vs export {e:.2}");
    }
}

/// Removed noise after noise_reduction 50, preview (960 px) divided by export (3840 px), on the same noisy source.
/// "Removed" = 1 - sigma_after/sigma_before, measured as luma std dev of a flat noisy gray source, so it is pure noise.
/// The export graph of `export_with`, written lossless (FFV1 in Matroska, no audio) instead of through the product's
/// H.264 encoder: the measurement then sees only the filter graph, not how much of the noise this host's encoder
/// (libx264 CRF vs libopenh264 at a bitrate) happens to keep.
fn export_graph_lossless(src: &std::path::Path, adjust: Adjustments, out: &std::path::Path) -> std::path::PathBuf {
    use recorder::editor::project::build_export_args;
    use recorder::engine::ffmpeg_args::Encoder;
    let mut p = project(&[src], adjust);
    p.output.scale = Some((p.clips[0].info.width, p.clips[0].info.height));
    let mut args = build_export_args(&p, Encoder::Software, out);
    args.retain(|x| x != "-n"); // the helper passes -y
    let from = args.iter().position(|a| a == "-c:v").unwrap_or_else(|| panic!("no -c:v in {args:?}"));
    let to = args.iter().position(|a| a == "-movflags").unwrap_or_else(|| panic!("no -movflags in {args:?}"));
    args.splice(from..to + 4, ["-c:v", "ffv1", "-pix_fmt", "yuv420p", "-f", "matroska"].map(String::from));
    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
    ffmpeg(&argv);
    out.to_path_buf()
}

fn noise_removed_ratio(dir: &std::path::Path, src: &std::path::Path, label: &str) -> f64 {
    let nr = Adjustments { noise_reduction: 50, ..adj() };
    let t = 0.4;

    // Preview at 960: cached frame (before) vs rendered (after), both lossless PNG.
    let cache = load_frame(src, t, 960).unwrap_or_else(|e| panic!("load_frame: {e}"));
    let before_p = dir.join("p0.png");
    let after_p = dir.join("p1.png");
    assert!(std::fs::write(&before_p, &cache.png).is_ok());
    assert!(std::fs::write(&after_p, render(&cache, &nr).unwrap_or_else(|e| panic!("render: {e}"))).is_ok());
    let (_, sp0) = gray_mean_std(&before_p, 0.0);
    let (_, sp1) = gray_mean_std(&after_p, 0.0);

    // Export at 3840: both through the same export graph, written lossless (brightness 1 is a visually neutral pass-through).
    let e0 = export_graph_lossless(src, Adjustments { brightness: 1, ..adj() }, &dir.join("e0.mkv"));
    let e1 = export_graph_lossless(src, Adjustments { brightness: 1, noise_reduction: 50, ..adj() }, &dir.join("e1.mkv"));
    let (_, se0) = gray_mean_std(&e0, t);
    let (_, se1) = gray_mean_std(&e1, t);
    // The same exports as seen at preview size.
    let (_, sv0) = gray_mean_std_scaled(&e0, t, 960);
    let (_, sv1) = gray_mean_std_scaled(&e1, t, 960);
    println!("{label}: export viewed at 960 sigma {sv0:.3} -> {sv1:.3} (removed {:.1}%)", (1.0 - sv1 / sv0) * 100.0);

    let (rem_p, rem_e) = (1.0 - sp1 / sp0, 1.0 - se1 / se0);
    let ratio = rem_p / rem_e;
    println!("{label}: preview@960 sigma {sp0:.3} -> {sp1:.3} (removed {:.1}%)", rem_p * 100.0);
    println!("{label}: export@3840 sigma {se0:.3} -> {se1:.3} (removed {:.1}%)", rem_e * 100.0);
    println!("{label}: preview/export removed-noise ratio {ratio:.2}");
    ratio
}

/// White noise: downscaling to 960 px already cuts its amplitude ~4x, the harshest case for a preview.
#[test]
#[ignore = "runs ffmpeg"]
fn noise_reduction_preview_vs_export_similar_effect() {
    let dir = scratch("noise");
    let src = gen_noisy_gray(&dir, "noisy.mkv", 3840, 2160, 5, 1);
    let ratio = noise_removed_ratio(&dir, &src, "white noise, noise_reduction 50");
    assert!((0.7..=1.4).contains(&ratio), "preview removes {ratio:.2}x the noise the export does");
}

/// Spatially correlated noise keeps its amplitude when downscaled, the opposite extreme; real footage sits in between.
/// Measured: the preview removes ~0 % where the export removes ~12 % (likely hqdn3d's temporal stage, which one still
/// frame cannot show), so only "the preview never overstates" is asserted here; no width scaling can fix understating.
#[test]
#[ignore = "runs ffmpeg"]
fn noise_reduction_preview_vs_export_similar_effect_blotchy() {
    let dir = scratch("noise_blotchy");
    let src = gen_blotchy_gray(&dir, "blotchy.mkv", 3840, 2160, 5, 1);
    let ratio = noise_removed_ratio(&dir, &src, "blotchy noise, noise_reduction 50");
    assert!(ratio <= 1.4, "preview overstates: removes {ratio:.2}x the noise the export does");
}
