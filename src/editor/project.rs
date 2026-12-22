use std::path::{Path, PathBuf};

use super::adjust::{filter_chain, Adjustments};
use super::probe::MediaInfo;
use crate::engine::ffmpeg_args::{video_codec_args_sized, Encoder};
use crate::settings::{Codec, Quality};

/// One source file plus the kept time ranges (seconds). Empty `segments` = whole clip.
#[derive(Clone, Debug)]
pub struct Clip {
    pub path: PathBuf,
    pub info: MediaInfo,
    pub segments: Vec<(f64, f64)>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum SubtitleMode {
    None,
    /// Selectable `mov_text` track; `language` is a 3-letter ISO 639-2 code (`SubtitleMode::embed` uses `eng`).
    Embed { path: PathBuf, language: String },
    Burn(PathBuf),
}

impl SubtitleMode {
    /// Embed `path` as an English track.
    pub fn embed(path: impl Into<PathBuf>) -> Self {
        SubtitleMode::Embed { path: path.into(), language: "eng".into() }
    }
}

#[derive(Clone, Debug)]
pub struct Output {
    pub fps: Option<u32>,
    pub smooth_fps: bool,
    pub scale: Option<(u32, u32)>,
    pub codec: Codec,
    /// The codec was never chosen: H.264 instead of HEVC when only software can encode (`settle_codec`).
    pub codec_auto: bool,
    /// Opus instead of AAC; used with AV1 only.
    pub opus: bool,
    pub quality: Quality,
    pub subtitles: SubtitleMode,
}

#[derive(Clone, Debug)]
pub struct EditProject {
    pub clips: Vec<Clip>,
    pub adjust: Adjustments,
    pub output: Output,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportKind {
    Copy,
    Reencode,
}

/// Checks everything `build_export_args` assumes. Messages name the clip (and segment) by 0-based index.
pub fn validate(p: &EditProject) -> Result<(), String> {
    if p.clips.is_empty() {
        return Err("project has no clips".into());
    }
    if let Some(f) = p.output.fps {
        if !(1..=240).contains(&f) {
            return Err(format!("output fps {f} must be between 1 and 240"));
        }
    }
    if p.output.smooth_fps && p.output.fps.is_none() {
        return Err("smooth fps needs a target fps".into());
    }
    // An SRT is made from the finished (cut) file, so its times only fit an export that is not cut or joined again.
    if p.output.subtitles != SubtitleMode::None && (p.clips.len() > 1 || p.clips.iter().any(|c| !c.segments.is_empty())) {
        return Err("subtitles apply to a finished export — export first, then add them".into());
    }
    if let SubtitleMode::Embed { language, .. } = &p.output.subtitles {
        if language.len() != 3 || !language.bytes().all(|b| b.is_ascii_alphabetic()) {
            return Err(format!("subtitle language {language:?} must be a 3-letter code such as eng"));
        }
    }
    if let Some((w, h)) = p.output.scale {
        if w < 2 || h < 2 {
            return Err(format!("output size {w}x{h} must be at least 2x2"));
        }
    }
    let needs_size = export_kind(p) == ExportKind::Reencode;
    for (i, c) in p.clips.iter().enumerate() {
        let info = &c.info;
        if !info.duration_s.is_finite() || info.duration_s <= 0.0 {
            return Err(format!("clip {i}: invalid duration {}", info.duration_s));
        }
        if !info.fps.is_finite() || !(0.0..=1000.0).contains(&info.fps) {
            return Err(format!("clip {i}: invalid fps {}", info.fps));
        }
        if needs_size && (info.width == 0 || info.height == 0) {
            return Err(format!("clip {i}: unknown size {}x{}", info.width, info.height));
        }
        let mut prev_end = 0.0;
        for (j, &(start, end)) in c.segments.iter().enumerate() {
            // Negated comparisons so NaN fails too.
            if !(start >= 0.0 && start < end && end <= info.duration_s + 0.001) {
                return Err(format!(
                    "clip {i} segment {j}: {start:.3}-{end:.3} is not within 0-{:.3}",
                    info.duration_s
                ));
            }
            if j > 0 && start < prev_end {
                return Err(format!("clip {i} segment {j}: overlaps or precedes segment {}", j - 1));
            }
            prev_end = end;
        }
    }
    if p.clips.len() > 1 && p.output.fps.is_none() && p.clips[0].info.fps.round() < 1.0 {
        return Err("clip 0: fps unknown, set an output fps to join clips".into());
    }
    Ok(())
}

/// `Copy` = stream copy is enough (one clip, at most one cut, nothing to re-render).
pub fn export_kind(p: &EditProject) -> ExportKind {
    let o = &p.output;
    let plain = p.clips.len() == 1
        && p.clips[0].segments.len() <= 1
        && p.adjust == Adjustments::default()
        && o.fps.is_none()
        && o.scale.is_none()
        && !matches!(o.subtitles, SubtitleMode::Burn(_))
        && fits_mp4(&p.clips[0].info);
    if plain { ExportKind::Copy } else { ExportKind::Reencode }
}

/// A stream copy goes into an MP4, which has no place for VP8 (a webm) or Vorbis that players accept.
fn fits_mp4(i: &MediaInfo) -> bool {
    matches!(i.vcodec.as_str(), "h264" | "hevc" | "av1" | "vp9" | "mpeg4" | "mpeg2video" | "mjpeg")
        && i.acodec.as_deref().is_none_or(|a| matches!(a, "aac" | "mp3" | "opus" | "ac3" | "eac3" | "flac" | "alac"))
}

/// Length of the exported video in seconds, for progress.
pub fn total_duration_s(p: &EditProject) -> f64 {
    p.clips
        .iter()
        .map(|c| {
            if c.segments.is_empty() {
                c.info.duration_s
            } else {
                c.segments.iter().map(|(s, e)| e - s).sum()
            }
        })
        .sum()
}

/// Escapes a path for use inside `subtitles='...'` (the caller adds the quotes); filter options and the graph are unquoted in two passes, so an apostrophe needs the option-level `\'` plus the graph-level close/escape/reopen: backslash, quote, backslash, quote, quote.
pub fn escape_filter_path(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/").replace(':', "\\:").replace('\'', "\\'\\''")
}

fn even(n: u32) -> u32 {
    n & !1
}

/// Audio of every item is brought to this before `concat`, which needs identical rate, format and layout.
const AUDIO_NORM: &str = "aresample=48000,aformat=sample_fmts=fltp:channel_layouts=stereo";

/// The `-filter_complex` graph and whether the output has audio. Assumes `validate` passed.
fn reencode_graph(p: &EditProject, first: &Clip) -> (String, bool) {
    // Audio whenever at least one clip has it; a clip without audio contributes silence of its length.
    let audio = p.clips.iter().any(|c| c.info.acodec.is_some());
    let items: Vec<(usize, Option<(f64, f64)>)> = p
        .clips
        .iter()
        .enumerate()
        .flat_map(|(ci, c)| {
            let segs: Vec<Option<(f64, f64)>> =
                if c.segments.is_empty() { vec![None] } else { c.segments.iter().map(|&s| Some(s)).collect() };
            segs.into_iter().map(move |s| (ci, s))
        })
        .collect();
    let multi = items.len() > 1;
    let (w0, h0) = (even(first.info.width), even(first.info.height));
    // With smooth_fps the post chain interpolates up to output.fps, so items must keep the source rate (exact, so
    // 29.97 does not become 30 and drift against the audio).
    let f0 = match p.output.fps {
        Some(f) if !p.output.smooth_fps => f.to_string(),
        _ if first.info.fps_num > 0 && first.info.fps_den == 1 => first.info.fps_num.to_string(),
        _ if first.info.fps_num > 0 && first.info.fps_den > 0 => format!("{}/{}", first.info.fps_num, first.info.fps_den),
        _ => (first.info.fps.round() as u32).to_string(),
    };

    let mut parts: Vec<String> = Vec::new();
    for (k, &(ci, seg)) in items.iter().enumerate() {
        let mut v: Vec<String> = Vec::new();
        if let Some((s, e)) = seg {
            v.push(format!("trim=start={s:.3}:end={e:.3}"));
            v.push("setpts=PTS-STARTPTS".into());
        }
        if multi {
            // Fit inside the first clip's frame and pad the rest, so a different aspect ratio is not stretched.
            v.push(format!("scale={w0}:{h0}:force_original_aspect_ratio=decrease:flags=lanczos"));
            v.push(format!("pad={w0}:{h0}:-1:-1"));
            v.push("setsar=1".into());
            v.push(format!("fps={f0}"));
        }
        if v.is_empty() {
            v.push("null".into());
        }
        parts.push(format!("[{ci}:v]{}[v{k}]", v.join(",")));
        if audio {
            let clip = &p.clips[ci];
            if clip.info.acodec.is_some() {
                let mut a: Vec<String> = Vec::new();
                if let Some((s, e)) = seg {
                    a.push(format!("atrim=start={s:.3}:end={e:.3}"));
                    a.push("asetpts=PTS-STARTPTS".into());
                }
                a.push(if multi { AUDIO_NORM.into() } else { "aresample=48000".into() });
                parts.push(format!("[{ci}:a]{}[a{k}]", a.join(",")));
            } else {
                let len = seg.map_or(clip.info.duration_s, |(s, e)| e - s);
                parts.push(format!("anullsrc=r=48000:cl=stereo:d={len:.3},aformat=sample_fmts=fltp:channel_layouts=stereo[a{k}]"));
            }
        }
    }
    let vin = if multi {
        let inputs: String = (0..items.len())
            .map(|k| if audio { format!("[v{k}][a{k}]") } else { format!("[v{k}]") })
            .collect();
        let n = items.len();
        parts.push(format!("{inputs}concat=n={n}:v=1:a={}[vc]{}", u8::from(audio), if audio { "[ac]" } else { "" }));
        "vc"
    } else {
        if audio {
            parts.push("[a0]anull[ac]".into());
        }
        "v0"
    };

    let mut post: Vec<String> = Vec::new();
    post.extend(filter_chain(&p.adjust, first.info.width, false));
    if let Some(n) = p.output.fps {
        post.push(if p.output.smooth_fps { format!("minterpolate=fps={n}:mi_mode=mci") } else { format!("fps={n}") });
    }
    if let Some((w, h)) = p.output.scale {
        post.push(format!("scale={}:{}:flags=lanczos", even(w), even(h)));
    }
    if let SubtitleMode::Burn(s) = &p.output.subtitles {
        post.push(format!("subtitles='{}'", escape_filter_path(s)));
    }
    // colortemperature/colorbalance/vibrance work in RGB; without this NVENC (which takes gbrp/yuv444p) would keep
    // 4:4:4, a file many players cannot play. Every encoder gets 4:2:0 here, so the encoder args need no pix_fmt.
    post.push("format=yuv420p".into());
    parts.push(format!("[{vin}]{}[vo]", post.join(",")));
    (parts.join(";"), audio)
}

/// Full ffmpeg argument vector (without the program name). Assumes `validate` passed.
pub fn build_export_args(p: &EditProject, enc: Encoder, out: &Path) -> Vec<String> {
    let mut a: Vec<String> = vec!["-n".into(), "-hide_banner".into()];
    let Some(first) = p.clips.first() else {
        return a;
    };
    let copy = export_kind(p) == ExportKind::Copy;
    for c in &p.clips {
        if let (true, Some(&(s, e))) = (copy, c.segments.first()) {
            a.extend(["-ss".into(), format!("{s:.3}"), "-to".into(), format!("{e:.3}")]);
        }
        a.extend(["-i".into(), c.path.to_string_lossy().into_owned()]);
    }
    let (sub_input, sub_lang) = match &p.output.subtitles {
        SubtitleMode::Embed { path, language } => {
            a.extend(["-i".into(), path.to_string_lossy().into_owned()]);
            (Some(p.clips.len()), language.as_str())
        }
        _ => (None, ""),
    };
    if copy {
        a.extend(["-c".into(), "copy".into()]);
        if first.info.vcodec == "hevc" {
            a.extend(["-tag:v".into(), "hvc1".into()]);
        }
        if sub_input.is_some() {
            // Not `-map 0`: that would also bring the source's own subtitle tracks, and `-metadata:s:s:0` could hit one.
            a.extend(["-map", "0:v", "-map", "0:a?"].map(String::from));
        }
    } else {
        let (graph, audio) = reencode_graph(p, first);
        a.extend(["-filter_complex".into(), graph, "-map".into(), "[vo]".into()]);
        if audio {
            a.extend(["-map".into(), "[ac]".into()]);
        }
        let (w, h) = p.output.scale.unwrap_or((first.info.width, first.info.height));
        let fps = p.output.fps.unwrap_or(first.info.fps.round() as u32).max(1);
        a.extend(video_codec_args_sized(p.output.codec, p.output.quality, enc, (w, h, fps)));
        if audio {
            let (name, rate) = if p.output.opus && p.output.codec == Codec::Av1 { ("libopus", "128k") } else { ("aac", "160k") };
            a.extend(["-c:a", name, "-b:a", rate].map(String::from));
        }
    }
    if let Some(n) = sub_input {
        a.extend(["-map".into(), format!("{n}:0")]);
        a.extend(["-c:s", "mov_text", "-metadata:s:s:0"].map(String::from));
        a.push(format!("language={sub_lang}"));
    }
    // `-f mp4` because the exporter writes to `<name>.part.mp4`-style temporary names.
    a.extend(["-movflags", "+faststart", "-f", "mp4"].map(String::from));
    a.push(out.to_string_lossy().into_owned());
    a
}

/// The encoder for the export, turning an unchosen HEVC into H.264 when only software can encode it.
pub fn settle_codec(p: &mut EditProject, choose: &dyn Fn(Codec) -> Encoder) -> Encoder {
    let enc = choose(p.output.codec);
    if p.output.codec_auto && p.output.codec == Codec::Hevc && enc == Encoder::Software {
        p.output.codec = Codec::H264;
        return choose(p.output.codec);
    }
    enc
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::{cmd, probe};

    fn clip(path: &str, w: u32, h: u32, fps: f64, dur: f64, audio: bool, segs: &[(f64, f64)]) -> Clip {
        Clip {
            path: PathBuf::from(path),
            info: MediaInfo {
                duration_s: dur,
                width: w,
                height: h,
                fps,
                fps_num: fps.round() as u32,
                fps_den: 1,
                pix_fmt: "yuv420p".into(),
                vcodec: "h264".into(),
                acodec: audio.then(|| "aac".to_string()),
                bit_rate: None,
                size_bytes: 0,
            },
            segments: segs.to_vec(),
        }
    }

    fn out_defaults() -> Output {
        Output {
            fps: None,
            smooth_fps: false,
            scale: None,
            codec: Codec::Hevc,
            codec_auto: false,
            opus: false,
            quality: Quality::Balanced,
            subtitles: SubtitleMode::None,
        }
    }

    fn project(clips: Vec<Clip>) -> EditProject {
        EditProject { clips, adjust: Adjustments::default(), output: out_defaults() }
    }

    fn one(segs: &[(f64, f64)]) -> EditProject {
        project(vec![clip("in.mp4", 1920, 1080, 60.0, 10.0, true, segs)])
    }

    fn args(p: &EditProject) -> Vec<String> {
        build_export_args(p, Encoder::Nvenc, Path::new("out.mp4"))
    }

    fn graph(a: &[String]) -> String {
        let i = a.iter().position(|x| x == "-filter_complex");
        match i.and_then(|i| a.get(i + 1)) {
            Some(g) => g.clone(),
            None => panic!("no -filter_complex in {a:?}"),
        }
    }

    fn has_pair(a: &[String], k: &str, v: &str) -> bool {
        a.windows(2).any(|w| w[0] == k && w[1] == v)
    }

    fn pos(hay: &str, needle: &str) -> usize {
        match hay.find(needle) {
            Some(i) => i,
            None => panic!("{needle:?} not in {hay:?}"),
        }
    }

    #[test]
    fn a_codec_mp4_cannot_hold_is_reencoded_instead_of_copied() {
        for (v, a) in [("vp8", "opus"), ("h264", "vorbis")] {
            let mut p = one(&[]);
            (p.clips[0].info.vcodec, p.clips[0].info.acodec) = (v.into(), Some(a.into()));
            assert_eq!(export_kind(&p), ExportKind::Reencode, "{v} {a}");
        }
        let mut p = one(&[]);
        (p.clips[0].info.vcodec, p.clips[0].info.acodec) = ("vp9".into(), Some("opus".into()));
        assert_eq!(export_kind(&p), ExportKind::Copy);
    }

    #[test]
    fn a_stream_copy_of_hevc_is_tagged_hvc1() {
        let mut p = one(&[(2.0, 5.0)]);
        p.clips[0].info.vcodec = "hevc".into();
        assert_eq!(export_kind(&p), ExportKind::Copy);
        assert!(has_pair(&args(&p), "-tag:v", "hvc1"), "{:?}", args(&p));
    }

    #[test]
    fn copy_cut_single_segment() {
        let p = one(&[(2.0, 5.0)]);
        assert_eq!(export_kind(&p), ExportKind::Copy);
        assert_eq!(
            args(&p),
            ["-n", "-hide_banner", "-ss", "2.000", "-to", "5.000", "-i", "in.mp4", "-c", "copy", "-movflags", "+faststart", "-f", "mp4", "out.mp4"]
        );
    }

    #[test]
    fn copy_whole_clip_no_ss() {
        let a = args(&one(&[]));
        assert!(!a.iter().any(|x| x == "-ss" || x == "-to"), "{a:?}");
        assert_eq!(a[..4], ["-n", "-hide_banner", "-i", "in.mp4"]);
    }

    #[test]
    fn kind_reencodes_when_adjusted_or_scaled_or_burned() {
        let mut p = one(&[]);
        p.adjust.exposure = 10;
        assert_eq!(export_kind(&p), ExportKind::Reencode);
        let mut p = one(&[]);
        p.output.scale = Some((1280, 720));
        assert_eq!(export_kind(&p), ExportKind::Reencode);
        let mut p = one(&[]);
        p.output.fps = Some(30);
        assert_eq!(export_kind(&p), ExportKind::Reencode);
        let mut p = one(&[]);
        p.output.subtitles = SubtitleMode::Burn("a.srt".into());
        assert_eq!(export_kind(&p), ExportKind::Reencode);
        let mut p = one(&[]);
        p.output.subtitles = SubtitleMode::embed("a.srt");
        assert_eq!(export_kind(&p), ExportKind::Copy);
        assert_eq!(export_kind(&one(&[(0.0, 1.0), (2.0, 3.0)])), ExportKind::Reencode);
        let two = project(vec![
            clip("a.mp4", 1920, 1080, 60.0, 10.0, true, &[]),
            clip("b.mp4", 1920, 1080, 60.0, 10.0, true, &[]),
        ]);
        assert_eq!(export_kind(&two), ExportKind::Reencode);
    }

    #[test]
    fn reencode_two_segments_uses_concat() {
        let a = args(&one(&[(2.0, 5.0), (7.0, 9.0)]));
        let g = graph(&a);
        assert!(g.contains("trim=start=2.000:end=5.000"), "{g}");
        assert!(g.contains("trim=start=7.000:end=9.000"), "{g}");
        assert!(g.contains("atrim=start=2.000:end=5.000"), "{g}");
        assert!(g.contains("[v0][a0][v1][a1]concat=n=2:v=1:a=1[vc][ac]"), "{g}");
        assert!(has_pair(&a, "-map", "[vo]") && has_pair(&a, "-map", "[ac]"), "{a:?}");
        assert!(has_pair(&a, "-c:v", "hevc_nvenc"), "{a:?}");
        assert!(has_pair(&a, "-c:a", "aac"), "{a:?}");
        assert_eq!(a.last().map(String::as_str), Some("out.mp4"));
    }

    #[test]
    fn single_item_skips_concat() {
        let mut p = one(&[(2.0, 5.0)]);
        p.adjust.exposure = 10;
        let a = args(&p);
        let g = graph(&a);
        assert!(!g.contains("concat") && !g.contains("setsar"), "{g}");
        assert!(g.contains("[a0]anull[ac]") && g.contains("[vo]"), "{g}");
        assert!(has_pair(&a, "-map", "[vo]") && has_pair(&a, "-map", "[ac]"), "{a:?}");
    }

    #[test]
    fn join_two_clips_normalizes_to_first() {
        let p = project(vec![
            clip("a.mp4", 1920, 1080, 60.0, 10.0, true, &[]),
            clip("b.mp4", 1280, 720, 30.0, 10.0, true, &[]),
        ]);
        let g = graph(&args(&p));
        let fit = "scale=1920:1080:force_original_aspect_ratio=decrease:flags=lanczos,pad=1920:1080:-1:-1,setsar=1,fps=60";
        assert_eq!(g.matches(fit).count(), 2, "{g}");
        assert!(g.contains("[0:v]") && g.contains("[1:v]") && g.contains("[1:a]"), "{g}");
    }

    #[test]
    fn mixed_audio_join_keeps_audio_with_silence_for_the_silent_clip() {
        let p = project(vec![
            clip("a.mp4", 1920, 1080, 60.0, 10.0, true, &[]),
            clip("b.mp4", 1920, 1080, 60.0, 4.0, false, &[]),
        ]);
        let a = args(&p);
        let g = graph(&a);
        assert!(g.contains("[0:a]aresample=48000,aformat=sample_fmts=fltp:channel_layouts=stereo[a0]"), "{g}");
        assert!(g.contains("anullsrc=r=48000:cl=stereo:d=4.000,aformat=sample_fmts=fltp:channel_layouts=stereo[a1]"), "{g}");
        assert!(!g.contains("[1:a]"), "{g}");
        assert!(g.contains("[v0][a0][v1][a1]concat=n=2:v=1:a=1[vc][ac]"), "{g}");
        assert!(has_pair(&a, "-map", "[ac]") && has_pair(&a, "-c:a", "aac"), "{a:?}");
    }

    #[test]
    fn silence_item_has_the_segment_length() {
        let p = project(vec![
            clip("a.mp4", 1920, 1080, 60.0, 10.0, false, &[(1.0, 3.5), (6.0, 7.0)]),
            clip("b.mp4", 1920, 1080, 60.0, 10.0, true, &[]),
        ]);
        let g = graph(&args(&p));
        assert!(g.contains("anullsrc=r=48000:cl=stereo:d=2.500,"), "{g}");
        assert!(g.contains("anullsrc=r=48000:cl=stereo:d=1.000,"), "{g}");
        assert!(g.contains("concat=n=3:v=1:a=1"), "{g}");
    }

    #[test]
    fn no_clip_with_audio_means_no_audio() {
        let p = project(vec![
            clip("a.mp4", 1920, 1080, 60.0, 10.0, false, &[]),
            clip("b.mp4", 1920, 1080, 60.0, 10.0, false, &[]),
        ]);
        let a = args(&p);
        let g = graph(&a);
        assert!(!g.contains("anullsrc") && !g.contains("[ac]") && g.contains("concat=n=2:v=1:a=0"), "{g}");
        assert!(!a.iter().any(|x| x == "-c:a" || x == "[ac]"), "{a:?}");
    }

    #[test]
    fn fps_30_to_60() {
        let mut p = one(&[]);
        p.adjust.exposure = 20;
        p.output.fps = Some(60);
        let g = graph(&args(&p));
        let adj = filter_chain(&p.adjust, 1920, false).unwrap_or_default();
        assert!(pos(&g, &adj) < pos(&g, "fps=60"), "{g}");
        assert!(g.contains(",fps=60,format=yuv420p[vo]"), "{g}");
    }

    #[test]
    fn smooth_fps_uses_minterpolate() {
        let mut p = one(&[]);
        p.output.fps = Some(60);
        p.output.smooth_fps = true;
        let g = graph(&args(&p));
        assert!(g.contains("minterpolate=fps=60:mi_mode=mci"), "{g}");
        assert!(!g.contains(",fps=60"), "{g}");
    }

    #[test]
    fn scale_after_fps() {
        let mut p = one(&[]);
        p.output.fps = Some(30);
        p.output.scale = Some((1280, 720));
        let g = graph(&args(&p));
        assert!(pos(&g, "fps=30") < pos(&g, "scale=1280:720:flags=lanczos"), "{g}");
    }

    #[test]
    fn odd_scale_is_rounded_to_even() {
        let mut p = one(&[]);
        p.output.scale = Some((1281, 721));
        let g = graph(&args(&p));
        assert!(g.contains("scale=1280:720:flags=lanczos"), "{g}");
    }

    #[test]
    fn no_post_filter_still_ends_in_yuv420p() {
        let g = graph(&args(&one(&[(1.0, 2.0), (3.0, 4.0)])));
        assert!(g.contains("[vc]format=yuv420p[vo]"), "{g}");
    }

    /// NVENC accepts gbrp/yuv444p, so an RGB-space filter would leave 4:4:4 (unplayable in many players) unless the
    /// graph itself converts back; the software encoder's `-pix_fmt` must not be what saves it.
    #[test]
    fn every_encoder_gets_yuv420p_from_the_graph() {
        for enc in [Encoder::Nvenc, Encoder::Amf, Encoder::Software] {
            let mut plain = one(&[(1.0, 2.0), (3.0, 4.0)]);
            let a = build_export_args(&plain, enc, Path::new("out.mp4"));
            assert!(graph(&a).ends_with("format=yuv420p[vo]"), "{enc:?}: {}", graph(&a));
            plain.adjust.warmth = 40;
            plain.adjust.tint = 30;
            plain.adjust.vibrance = 30;
            let g = graph(&build_export_args(&plain, enc, Path::new("out.mp4")));
            let (chain, tail) = (pos(&g, "colortemperature"), pos(&g, "format=yuv420p[vo]"));
            assert!(chain < tail && g.ends_with("format=yuv420p[vo]"), "{enc:?}: {g}");
        }
    }

    #[test]
    fn adjustments_precede_fps_and_scale() {
        let mut p = one(&[]);
        p.adjust.contrast = 30;
        p.output.fps = Some(30);
        p.output.scale = Some((1280, 720));
        p.output.subtitles = SubtitleMode::Burn("s.srt".into());
        let g = graph(&args(&p));
        let adj = filter_chain(&p.adjust, 1920, false).unwrap_or_default();
        let (a, f, s, b) = (pos(&g, &adj), pos(&g, "fps=30"), pos(&g, "scale=1280"), pos(&g, "subtitles="));
        assert!(a < f && f < s && s < b, "{g}");
    }

    #[test]
    fn embed_adds_subtitle_input_and_map() {
        let mut p = one(&[]);
        p.output.subtitles = SubtitleMode::embed("s.srt");
        let a = args(&p);
        assert_eq!(a.iter().filter(|x| *x == "-i").count(), 2, "{a:?}");
        let last_i = a.iter().rposition(|x| x == "-i").unwrap_or(0);
        assert_eq!(a[last_i + 1], "s.srt");
        assert!(has_pair(&a, "-map", "0:v") && has_pair(&a, "-map", "0:a?") && has_pair(&a, "-map", "1:0"), "{a:?}");
        assert!(!has_pair(&a, "-map", "0"), "must not map the source's own subtitle tracks: {a:?}");
        assert!(has_pair(&a, "-c:s", "mov_text") && has_pair(&a, "-metadata:s:s:0", "language=eng"), "{a:?}");
        p.output.subtitles = SubtitleMode::Embed { path: "s.srt".into(), language: "deu".into() };
        assert!(has_pair(&args(&p), "-metadata:s:s:0", "language=deu"));

        p.adjust.exposure = 10;
        let a = args(&p);
        assert!(has_pair(&a, "-map", "1:0") && has_pair(&a, "-c:s", "mov_text"), "{a:?}");
        assert!(has_pair(&a, "-map", "[vo]"), "{a:?}");
    }

    #[test]
    fn subtitles_need_one_whole_clip() {
        // Spelled out here on purpose (not shared with the production string), so a typo in either is caught.
        let msg = "subtitles apply to a finished export — export first, then add them".to_string();
        let two = || {
            project(vec![
                clip("a.mp4", 1920, 1080, 60.0, 10.0, true, &[]),
                clip("b.mp4", 1920, 1080, 60.0, 10.0, true, &[]),
            ])
        };
        let mut p = one(&[(1.0, 2.0)]);
        p.output.subtitles = SubtitleMode::embed("s.srt");
        assert_eq!(validate(&p), Err(msg.clone()));
        p.output.subtitles = SubtitleMode::Burn("s.srt".into());
        assert_eq!(validate(&p), Err(msg.clone()));
        let mut p = two();
        p.output.subtitles = SubtitleMode::Burn("s.srt".into());
        assert_eq!(validate(&p), Err(msg.clone()));
        p.output.subtitles = SubtitleMode::embed("s.srt");
        assert_eq!(validate(&p), Err(msg.clone()));
        // One whole clip is fine, and Embed on it stays a stream copy.
        let mut p = one(&[]);
        p.output.subtitles = SubtitleMode::embed("s.srt");
        assert_eq!(validate(&p), Ok(()));
        assert_eq!(export_kind(&p), ExportKind::Copy);
        p.output.subtitles = SubtitleMode::Burn("s.srt".into());
        assert_eq!(validate(&p), Ok(()));
        // No subtitles: cuts and joins are unaffected.
        assert_eq!(validate(&one(&[(1.0, 2.0), (3.0, 4.0)])), Ok(()));
        assert_eq!(validate(&two()), Ok(()));
    }

    #[test]
    fn burn_uses_escaped_subtitles_filter() {
        let mut p = one(&[]);
        p.output.subtitles = SubtitleMode::Burn(PathBuf::from("C:\\subs\\a.srt"));
        let g = graph(&args(&p));
        assert!(g.contains("subtitles='C\\:/subs/a.srt',format=yuv420p[vo]"), "{g}");
    }

    #[test]
    fn subtitle_path_is_escaped() {
        assert_eq!(escape_filter_path(Path::new("C:\\Users\\Bang Ngo\\a'b.srt")), "C\\:/Users/Bang Ngo/a\\'\\''b.srt");
    }

    fn err_of(p: &EditProject) -> String {
        validate(p).err().unwrap_or_default()
    }

    #[test]
    fn validate_rejects_bad_segments() {
        assert!(validate(&one(&[(2.0, 5.0), (5.0, 10.0)])).is_ok());
        assert!(validate(&project(vec![])).is_err());
        for (segs, idx) in [
            (vec![(-1.0, 2.0)], "segment 0"),
            (vec![(1.0, 2.0), (3.0, 3.0)], "segment 1"),
            (vec![(1.0, 11.0)], "segment 0"),
            (vec![(1.0, 4.0), (3.0, 6.0)], "segment 1"),
            (vec![(5.0, 6.0), (1.0, 2.0)], "segment 1"),
        ] {
            let e = err_of(&one(&segs));
            assert!(e.contains("clip 0") && e.contains(idx), "{segs:?} -> {e:?}");
        }
        let e = err_of(&project(vec![
            clip("a.mp4", 1920, 1080, 60.0, 10.0, true, &[]),
            clip("b.mp4", 1920, 1080, 60.0, 10.0, true, &[(4.0, 3.0)]),
        ]));
        assert!(e.contains("clip 1") && e.contains("segment 0"), "{e}");
    }

    /// The editor export takes its software encoder from the same resolution as recording (`encoder_name`): when the
    /// probe found no libx264 the argv names libopenh264 with a bitrate and no libx264 / CRF literal is left behind.
    #[test]
    fn export_uses_the_same_software_resolution() {
        let mut p = one(&[(1.0, 2.0)]);
        p.adjust.exposure = 5; // a re-encode: a plain trim is a stream copy and names no encoder
        let a = crate::engine::ffmpeg_args::with_software("libopenh264", || build_export_args(&p, Encoder::Software, Path::new("out.mp4")));
        let line = a.join(" ");
        assert!(line.contains("-c:v libopenh264") && line.contains("-b:v"), "{line}");
        assert!(!line.contains("libx264") && !line.contains("-crf"), "{line}");
        let a = crate::engine::ffmpeg_args::with_software("libx264", || build_export_args(&p, Encoder::Software, Path::new("out.mp4")));
        assert!(a.join(" ").contains("-c:v libx264 -crf"), "{a:?}");
    }

    #[test]
    fn validate_rejects_bad_fps_and_scale() {
        for f in [0, 241] {
            let mut p = one(&[]);
            p.output.fps = Some(f);
            assert!(validate(&p).is_err(), "fps {f}");
        }
        for s in [(0, 720), (1280, 0)] {
            let mut p = one(&[]);
            p.output.scale = Some(s);
            assert!(validate(&p).is_err(), "scale {s:?}");
        }
        let mut p = one(&[]);
        p.output.fps = Some(240);
        p.output.scale = Some((2, 2));
        assert!(validate(&p).is_ok());
    }

    #[test]
    fn validate_rejects_bad_media_info() {
        for d in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            let p = project(vec![clip("a.mp4", 1920, 1080, 60.0, d, true, &[])]);
            let e = err_of(&p);
            assert!(e.contains("clip 0") && e.contains("duration"), "{d}: {e}");
        }
        for f in [-1.0, f64::NAN, f64::INFINITY] {
            let p = project(vec![clip("a.mp4", 1920, 1080, f, 10.0, true, &[])]);
            let e = err_of(&p);
            assert!(e.contains("clip 0") && e.contains("fps"), "{f}: {e}");
        }
        // zero size only matters when scale is needed (re-encode or join)
        assert!(validate(&project(vec![clip("a.mp4", 0, 0, 60.0, 10.0, true, &[])])).is_ok());
        let mut p = project(vec![clip("a.mp4", 0, 1080, 60.0, 10.0, true, &[])]);
        p.adjust.exposure = 5;
        let e = err_of(&p);
        assert!(e.contains("clip 0") && e.contains("size"), "{e}");
        let p = project(vec![
            clip("a.mp4", 1920, 1080, 60.0, 10.0, true, &[]),
            clip("b.mp4", 1280, 0, 30.0, 10.0, true, &[]),
        ]);
        let e = err_of(&p);
        assert!(e.contains("clip 1") && e.contains("size"), "{e}");
    }

    #[test]
    fn total_duration_sums_segments() {
        assert!((total_duration_s(&one(&[(2.0, 5.0), (7.0, 9.0)])) - 5.0).abs() < 1e-9);
        let p = project(vec![
            clip("a.mp4", 1920, 1080, 60.0, 10.0, true, &[(0.0, 1.5)]),
            clip("b.mp4", 1920, 1080, 60.0, 4.0, true, &[]),
        ]);
        assert!((total_duration_s(&p) - 5.5).abs() < 1e-9);
    }

    #[test]
    fn smooth_fps_join_normalizes_to_first_clip_fps() {
        let mut p = project(vec![
            clip("a.mp4", 1920, 1080, 30.0, 10.0, true, &[]),
            clip("b.mp4", 1920, 1080, 25.0, 10.0, true, &[]),
        ]);
        p.output.fps = Some(60);
        p.output.smooth_fps = true;
        let g = graph(&args(&p));
        assert_eq!(g.matches("pad=1920:1080:-1:-1,setsar=1,fps=30").count(), 2, "{g}");
        assert!(g.contains("minterpolate=fps=60:mi_mode=mci"), "{g}");
        assert!(!g.contains("fps=60,setsar"), "{g}");
    }

    #[test]
    fn join_keeps_the_aspect_ratio_by_padding() {
        let p = project(vec![
            clip("a.mp4", 1280, 720, 30.0, 10.0, true, &[]),
            clip("b.mp4", 640, 480, 30.0, 10.0, true, &[]),
        ]);
        let g = graph(&args(&p));
        let fit = "scale=1280:720:force_original_aspect_ratio=decrease:flags=lanczos,pad=1280:720:-1:-1,setsar=1,fps=30";
        assert!(g.contains(&format!("[1:v]{fit}[v1]")), "{g}");
        assert!(!g.contains("scale=1280:720:flags=lanczos"), "plain stretching scale is gone: {g}");
    }

    #[test]
    fn ntsc_join_uses_the_exact_rational_rate() {
        let mut a = clip("a.mp4", 1920, 1080, 29.97, 10.0, true, &[]);
        a.info.fps_num = 30000;
        a.info.fps_den = 1001;
        let p = project(vec![a, clip("b.mp4", 1920, 1080, 25.0, 10.0, true, &[])]);
        let g = graph(&args(&p));
        assert_eq!(g.matches("setsar=1,fps=30000/1001").count(), 2, "{g}");
        // An explicit output rate still wins.
        let mut p = p;
        p.output.fps = Some(60);
        assert!(graph(&args(&p)).contains("setsar=1,fps=60[v"));
    }

    #[test]
    fn validate_rejects_bad_subtitle_language() {
        for l in ["", "en", "english", "e1g", "en;"] {
            let mut p = one(&[]);
            p.output.subtitles = SubtitleMode::Embed { path: "s.srt".into(), language: l.into() };
            assert!(err_of(&p).contains("subtitle language"), "{l:?}");
        }
        let mut p = one(&[]);
        p.output.subtitles = SubtitleMode::embed("s.srt");
        assert!(validate(&p).is_ok());
    }

    #[test]
    fn validate_rejects_smooth_fps_without_target() {
        let mut p = one(&[]);
        p.output.smooth_fps = true;
        assert!(err_of(&p).contains("smooth fps needs a target fps"));
        p.output.fps = Some(60);
        assert!(validate(&p).is_ok());
    }

    #[test]
    fn validate_rejects_extreme_clip_fps_and_tiny_scale() {
        let p = project(vec![clip("a.mp4", 1920, 1080, 1000.5, 10.0, true, &[])]);
        let e = err_of(&p);
        assert!(e.contains("clip 0") && e.contains("fps"), "{e}");
        assert!(validate(&project(vec![clip("a.mp4", 1920, 1080, 1000.0, 10.0, true, &[])])).is_ok());
        for s in [(1, 720), (1280, 1)] {
            let mut p = one(&[]);
            p.output.scale = Some(s);
            assert!(validate(&p).is_err(), "scale {s:?}");
        }
    }

    #[test]
    #[ignore = "runs ffmpeg"]
    fn burn_subtitles_with_apostrophe_path_runs_in_ffmpeg() {
        let base = std::env::temp_dir().join(format!("editor_burn_test_{}", std::process::id()));
        // temp paths on Windows already carry a drive colon; the first folder adds an apostrophe and a space.
        for sub in ["it's a dir", "plain dir"] {
            let dir = base.join(sub);
            assert!(std::fs::create_dir_all(&dir).is_ok());
            let srt = dir.join("its.srt");
            assert!(std::fs::write(&srt, "1\n00:00:00,000 --> 00:00:00,800\nhello\n").is_ok());
            let src = dir.join("in.mp4");
            make_clip(&src, "320x180", 25);
            let info = match probe::probe(&src) {
                Ok(i) => i,
                Err(e) => panic!("probe {src:?}: {e}"),
            };
            let mut proj = project(vec![Clip { path: src.clone(), info, segments: vec![] }]);
            proj.output.subtitles = SubtitleMode::Burn(srt);
            assert_eq!(validate(&proj), Ok(()));
            let out = dir.join("out.mp4");
            // the encoder this ffmpeg really has: H.264 (Fedora has no libx265), resolved by the trial encode
            let mut proj = proj;
            proj.output.codec = crate::settings::Codec::H264;
            let soft = crate::engine::ffmpeg::software_encoder(crate::settings::Codec::H264).unwrap_or_else(|e| panic!("{e}"));
            let argv = crate::engine::ffmpeg_args::with_software(soft, || build_export_args(&proj, Encoder::Software, &out));
            let res = match cmd::command("ffmpeg").args(&argv).output() {
                Ok(r) => r,
                Err(e) => panic!("ffmpeg not found on PATH or failed to start: {e}"),
            };
            assert!(res.status.success(), "{sub}: {argv:?}\n{}", String::from_utf8_lossy(&res.stderr));
            assert!(out.exists(), "{sub}: no output");
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    fn make_clip(path: &Path, size: &str, rate: u32) {
        let video = format!("testsrc2=s={size}:r={rate}:d=2");
        let status = cmd::command("ffmpeg")
            .args(["-y", "-hide_banner", "-v", "error", "-f", "lavfi", "-i"])
            .arg(video)
            .args(["-f", "lavfi", "-i", "sine=frequency=440:d=2"])
            .args(crate::engine::ffmpeg_args::test_h264_args())
            .args(["-pix_fmt", "yuv420p", "-c:a", "aac"])
            .arg(path)
            .status();
        match status {
            Ok(s) => assert!(s.success(), "ffmpeg failed generating {path:?}"),
            Err(e) => panic!("ffmpeg not found on PATH or failed to start: {e}"),
        }
    }

    #[test]
    #[ignore = "runs ffmpeg"]
    fn exported_args_run_in_ffmpeg() {
        let dir = std::env::temp_dir().join(format!("editor_project_test_{}", std::process::id()));
        assert!(std::fs::create_dir_all(&dir).is_ok());
        let (a, b, out) = (dir.join("a.mp4"), dir.join("b.mp4"), dir.join("out.mp4"));
        make_clip(&a, "640x360", 30);
        make_clip(&b, "320x180", 25);
        let probe_ok = |p: &Path| match probe::probe(p) {
            Ok(i) => i,
            Err(e) => panic!("probe {p:?}: {e}"),
        };
        let proj = project(vec![
            Clip { path: a.clone(), info: probe_ok(&a), segments: vec![(0.5, 1.5)] },
            Clip { path: b.clone(), info: probe_ok(&b), segments: vec![] },
        ]);
        assert_eq!(validate(&proj), Ok(()));
        let expected = total_duration_s(&proj);
        assert!((expected - 3.0).abs() < 0.05, "{expected}");

        // the encoder this ffmpeg really has: H.264 (Fedora has no libx265), resolved by the trial encode
        let mut proj = proj;
        proj.output.codec = crate::settings::Codec::H264;
        let soft = crate::engine::ffmpeg::software_encoder(crate::settings::Codec::H264).unwrap_or_else(|e| panic!("{e}"));
        let argv = crate::engine::ffmpeg_args::with_software(soft, || build_export_args(&proj, Encoder::Software, &out));
        let res = match cmd::command("ffmpeg").args(&argv).output() {
            Ok(r) => r,
            Err(e) => panic!("ffmpeg not found on PATH or failed to start: {e}"),
        };
        assert!(res.status.success(), "{argv:?}\n{}", String::from_utf8_lossy(&res.stderr));
        let info = probe_ok(&out);
        assert!((info.duration_s - expected).abs() < 0.3, "{} vs {expected}", info.duration_s);
        assert_eq!((info.width, info.height), (640, 360));
        assert!(info.acodec.is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn av1_export_uses_svtav1_and_opus_when_asked() {
        let mut p = project(vec![clip("a.mp4", 1280, 720, 30.0, 5.0, true, &[])]);
        p.output.codec = Codec::Av1;
        p.output.scale = Some((640, 360));
        let j = build_export_args(&p, Encoder::Software, Path::new("o.mp4")).join(" ");
        assert!(j.contains("-c:v libsvtav1 -crf 34 -preset 8") && j.contains("-c:a aac -b:a 160k"), "{j}");
        p.output.opus = true;
        let j = build_export_args(&p, Encoder::Software, Path::new("o.mp4")).join(" ");
        assert!(j.contains("-c:a libopus -b:a 128k"), "{j}");
        // Opus is an AV1 option only
        p.output.codec = Codec::H264;
        assert!(build_export_args(&p, Encoder::Software, Path::new("o.mp4")).join(" ").contains("-c:a aac"));
    }

    #[test]
    fn automatic_export_codec_becomes_h264_without_a_gpu() {
        let mut p = project(vec![clip("a.mp4", 1280, 720, 30.0, 5.0, true, &[])]);
        p.output.codec_auto = true;
        let mut q = p.clone();
        assert_eq!(settle_codec(&mut q, &|_| Encoder::Software), Encoder::Software);
        assert_eq!(q.output.codec, Codec::H264);
        let mut q = p.clone();
        settle_codec(&mut q, &|_| Encoder::Nvenc);
        assert_eq!(q.output.codec, Codec::Hevc);
        p.output.codec_auto = false;
        settle_codec(&mut p, &|_| Encoder::Software);
        assert_eq!(p.output.codec, Codec::Hevc);
    }
}
