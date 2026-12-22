//! Caption and title-card text: line wrapping and the ASS file the `ass` filter burns in.

use std::fmt::Write as _;
use std::path::Path;

use unicode_segmentation::UnicodeSegmentation;

use super::fonts::{is_wide, scripts_of, Font, Script};
use super::shrink::{rate_args, Budget};
use super::{Meta, Verdict};
use crate::editor::probe::MediaInfo;
use crate::editor::project::escape_filter_path;
use crate::engine::ffmpeg_args::{openh264_kbps, quality_value, OPENH264};
use crate::i18n::{tr, trf};
use crate::settings::{Codec, Quality};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssStyle {
    /// Outlined text at the bottom.
    Caption,
    /// Centred text on the title card.
    Intro,
}

/// Punctuation that may not start a line, and punctuation or Thai leading vowels that may not end one.
const NO_START: &str = "。、，．：；！？）」』】〉》〕｝.,!?:;)]}%ๆฯ";
const NO_END: &str = "（「『【〈《〔｛([{เแโใไ";

struct Token<'a> {
    space: bool,
    graphemes: Vec<&'a str>,
    /// Latin or Hangul: the next such grapheme belongs to the same word.
    word: bool,
}

fn width(grapheme: &str) -> usize {
    if grapheme.chars().next().is_some_and(is_wide) {
        2
    } else {
        1
    }
}

/// Lines of at most `max_cells` (wide graphemes count 2). Lines break at spaces, between CJK characters and between
/// Thai graphemes (no dictionary).
pub fn wrap(text: &str, max_cells: usize) -> Vec<String> {
    let max = max_cells.max(2);
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        let mut line = String::new();
        let mut used = 0;
        for token in tokens(paragraph) {
            let cells: usize = token.graphemes.iter().map(|g| width(g)).sum();
            let space = usize::from(token.space && used > 0);
            if used + space + cells <= max {
                if space == 1 {
                    line.push(' ');
                }
                line.extend(token.graphemes.iter().copied());
                used += space + cells;
                continue;
            }
            if used > 0 {
                lines.push(std::mem::take(&mut line));
                used = 0;
            }
            // Only a token longer than a whole line is split.
            for g in token.graphemes {
                if used > 0 && used + width(g) > max {
                    lines.push(std::mem::take(&mut line));
                    used = 0;
                }
                line.push_str(g);
                used += width(g);
            }
        }
        if used > 0 {
            lines.push(line);
        }
    }
    lines
}

fn is_hangul_syllable(c: char) -> bool {
    matches!(c, '\u{ac00}'..='\u{d7a3}')
}

fn tokens(paragraph: &str) -> Vec<Token<'_>> {
    let mut out: Vec<Token> = Vec::new();
    let mut space = false;
    for g in paragraph.graphemes(true) {
        let Some(c) = g.chars().next() else { continue };
        if c.is_whitespace() {
            space = true;
            continue;
        }
        if c.is_control() {
            continue;
        }
        let word = !matches!(c, '\u{0e00}'..='\u{0e7f}') && (!is_wide(c) || is_hangul_syllable(c));
        match out.last_mut() {
            Some(t)
                if !space
                    && (t.word && word
                        || NO_START.contains(c)
                        || t.graphemes.last().is_some_and(|last| NO_END.contains(last))) =>
            {
                t.graphemes.push(g);
                t.word = word;
            }
            _ => out.push(Token { space, graphemes: vec![g], word }),
        }
        space = false;
    }
    out
}

/// An ASS file for a `size` video. `cues` are (start, end, text) in seconds; the text is shown literally.
pub fn ass(size: (u32, u32), cues: &[(f64, f64, String)], fonts: &[(Script, Font)], language: &str, style: AssStyle) -> String {
    let (width, height) = size;
    let (divisor, alignment) = match style {
        AssStyle::Caption => (18, 2),
        AssStyle::Intro => (12, 5),
    };
    // A portrait video takes its text size from the width.
    let font_size = (height.min(width * 9 / 16) / divisor).max(12);
    let outline = if style == AssStyle::Caption { (font_size / 16).max(1) } else { 0 };
    let (margin_x, margin_y) = (width / 20, height / 20);
    // A cell is about 0.55 of the font size.
    let max_cells = (f64::from(width - 2 * margin_x) / (f64::from(font_size) * 0.55)) as usize;

    let family = |script: Script| {
        let font = fonts.iter().find(|(s, _)| *s == script).or_else(|| fonts.iter().find(|(s, _)| *s == Script::Latin));
        font.or_else(|| fonts.first()).map_or("", |(_, f)| f.family.as_str())
    };
    let base = family(Script::Latin);
    let tag: String = language.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
    let tag = if tag.is_empty() || tag == "auto" { String::new() } else { format!("Language: {tag}\n") };

    let mut out = format!(
        "[Script Info]\nScriptType: v4.00+\nPlayResX: {width}\nPlayResY: {height}\nWrapStyle: 0\n\
         ScaledBorderAndShadow: yes\n{tag}\n[V4+ Styles]\n\
         Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, \
         Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, \
         MarginR, MarginV, Encoding\n\
         Style: Default,{base},{font_size},&H00FFFFFF,&H00FFFFFF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,\
         {outline},0,{alignment},{margin_x},{margin_x},{margin_y},1\n\n\
         [Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n"
    );
    for (start, end, text) in cues {
        // Scripts are read from the whole cue, so kana on one line decides the Han face on another.
        let joined = wrap(text, max_cells).join("\n");
        if joined.is_empty() {
            continue;
        }
        let body: String = scripts_of(&joined, language)
            .into_iter()
            .map(|(range, script)| format!("{{\\fn{}}}{}", family(script), escape(&joined[range])))
            .collect();
        let _ = writeln!(out, "Dialogue: 0,{},{},Default,,0,0,0,,{body}", time(*start), time(*end));
    }
    out
}

/// Text shown literally: a word joiner after `\` stops it starting an escape, braces are escaped so they open no tag.
fn escape(text: &str) -> String {
    text.replace('\\', "\\\u{2060}").replace('{', "\\{").replace('}', "\\}").replace('\n', "\\N")
}

fn time(seconds: f64) -> String {
    let cs = (seconds.max(0.0) * 100.0).round() as u64;
    format!("{}:{:02}:{:02}.{:02}", cs / 360_000, cs / 6000 % 60, cs / 100 % 60, cs % 100)
}

/// Length of the title card.
pub const INTRO_S: f64 = 3.0;

/// The one encode of a workflow. The ASS files are written for `output_size`; `soft_srt` is already shifted past the
/// card, the cue times of `caption_ass` are those of the source.
pub struct Encode<'a> {
    pub source: &'a Path,
    pub info: &'a MediaInfo,
    pub budget: Option<Budget>,
    pub intro_ass: Option<&'a Path>,
    pub caption_ass: Option<&'a Path>,
    pub soft_srt: Option<&'a Path>,
    pub fonts_dir: &'a Path,
    pub encoder: &'a str,
}

/// Width and height of the encoded video: the budget's height at the source's shape, both even as yuv420p needs.
pub fn output_size(info: &MediaInfo, budget: Option<Budget>) -> (u32, u32) {
    let even = |n: u32| (n & !1).max(2);
    match budget {
        None => (even(info.width), even(info.height)),
        Some(b) => {
            let height = even(b.height);
            let width = f64::from(info.width) * f64::from(height) / f64::from(info.height.max(1));
            (even((width / 2.0).round() as u32 * 2), height)
        }
    }
}

/// ffmpeg arguments writing `out`: one filter graph scales the source, burns the captions and puts the title card in
/// front of it.
pub fn encode_args(e: &Encode, out: &Path) -> Vec<String> {
    let (width, height) = output_size(e.info, e.budget);
    let info = e.info;
    let fps = match e.budget {
        Some(b) => b.fps.to_string(),
        None if info.fps_num > 0 && info.fps_den > 0 => format!("{}/{}", info.fps_num, info.fps_den),
        None => "30".into(),
    };
    let burn = |file: &Path| format!(",ass='{}':fontsdir='{}'", escape_filter_path(file), escape_filter_path(e.fonts_dir));
    let captions = e.caption_ass.map(burn).unwrap_or_default();
    let audio = info.acodec.is_some();
    let mut graph = format!("[0:v:0]scale={width}:{height},fps={fps},setsar=1{captions},format=yuv420p");
    let mut audio_map = audio.then_some("0:a:0");
    if let Some(card) = e.intro_ass {
        let _ = write!(
            graph,
            "[main];color=c=black:s={width}x{height}:r={fps}:d={INTRO_S},setsar=1{},format=yuv420p[intro];",
            burn(card)
        );
        if audio {
            // concat needs both parts in one rate and layout
            let _ = write!(
                graph,
                "anullsrc=r=48000:cl=stereo,atrim=duration={INTRO_S}[ia];\
                 [0:a:0]aresample=48000,aformat=sample_fmts=fltp:channel_layouts=stereo[ma];\
                 [intro][ia][main][ma]concat=n=2:v=1:a=1[v][a]"
            );
            audio_map = Some("[a]");
        } else {
            graph.push_str("[intro][main]concat=n=2:v=1:a=0[v]");
        }
    } else {
        graph.push_str("[v]");
    }

    let text = |p: &Path| p.to_string_lossy().into_owned();
    let mut args: Vec<String> = ["-n", "-hide_banner", "-v", "error", "-progress", "pipe:1", "-i"].map(String::from).to_vec();
    args.push(text(e.source));
    if let Some(srt) = e.soft_srt {
        args.extend(["-i".into(), text(srt)]);
    }
    args.extend(["-filter_complex".into(), graph, "-map".into(), "[v]".into()]);
    if let Some(a) = audio_map {
        args.extend(["-map".into(), a.into()]);
    }
    if e.soft_srt.is_some() {
        args.extend(["-map", "1:0", "-c:s", "mov_text"].map(String::from));
    }
    match e.budget {
        Some(b) => args.extend(rate_args(&b, e.encoder)),
        None => args.extend(quality_args(e, (width, height))),
    }
    args.push(text(out));
    args
}

/// The encode without a size limit: `Quality::Balanced`.
fn quality_args(e: &Encode, (width, height): (u32, u32)) -> Vec<String> {
    let mut args: Vec<String> = ["-c:v", e.encoder, "-pix_fmt", "yuv420p"].map(String::from).to_vec();
    // libopenh264 has no CRF
    if e.encoder == OPENH264 {
        let fps = if e.info.fps > 0.0 { e.info.fps.round() as u32 } else { 30 };
        args.extend(["-b:v".into(), format!("{}k", openh264_kbps(Quality::Balanced, width, height, fps))]);
    } else {
        args.extend(["-crf".into(), quality_value(Codec::H264, Quality::Balanced).to_string()]);
    }
    if e.info.acodec.is_some() {
        args.extend(["-c:a", "aac", "-b:a", "160k"].map(String::from));
    } else {
        args.push("-an".into());
    }
    args.extend(["-movflags", "+faststart"].map(String::from));
    args
}

/// Lines of the title card; what the user left empty is not there.
pub fn intro_lines(meta: &Meta) -> Vec<String> {
    let one_line = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut lines = Vec::new();
    let ticket = one_line(&meta.ticket);
    if !ticket.is_empty() {
        lines.push(ticket);
    }
    let build = one_line(&meta.build);
    if !build.is_empty() {
        lines.push(trf("Build: {0}", &[&build]));
    }
    if let Some(verdict) = meta.verdict {
        lines.push(match verdict {
            Verdict::Pass => tr("Result: Pass").into_owned(),
            Verdict::Fail => tr("Result: Fail").into_owned(),
        });
    }
    lines
}

/// `srt` with every cue `by_s` later.
pub fn shift_srt(srt: &str, by_s: f64) -> String {
    let stamp = |s: f64| {
        let ms = ((s + by_s).max(0.0) * 1000.0).round() as u64;
        format!("{:02}:{:02}:{:02},{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000)
    };
    parse_srt(srt)
        .iter()
        .enumerate()
        .map(|(n, (start, end, text))| format!("{}\n{} --> {}\n{text}\n\n", n + 1, stamp(*start), stamp(*end)))
        .collect()
}

/// The cues of an SRT file as (start, end, text) in seconds. A block without a timing line or text is skipped.
pub fn parse_srt(srt: &str) -> Vec<(f64, f64, String)> {
    let seconds = |stamp: &str| -> Option<f64> {
        let (clock, ms) = stamp.trim().split_once(',')?;
        let mut total = 0;
        for part in clock.split(':') {
            total = total * 60 + part.parse::<u32>().ok()?;
        }
        Some(f64::from(total) + f64::from(ms.parse::<u32>().ok()?) / 1000.0)
    };
    let mut cues = Vec::new();
    let mut lines = srt.trim_start_matches('\u{feff}').lines();
    while let Some(line) = lines.next() {
        let Some((start, end)) = line.split_once("-->") else { continue };
        let text: Vec<&str> = lines.by_ref().take_while(|l| !l.trim().is_empty()).collect();
        if let (Some(start), Some(end), false) = (seconds(start), seconds(end), text.is_empty()) {
            cues.push((start, end, text.join("\n")));
        }
    }
    cues
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cells(line: &str) -> usize {
        line.graphemes(true).map(width).sum()
    }

    fn fonts() -> Vec<(Script, Font)> {
        [(Script::Latin, "Noto Sans"), (Script::Thai, "Noto Sans Thai"), (Script::Japanese, "Noto Sans CJK JP")]
            .map(|(s, f)| (s, Font { file: "f".into(), family: f.into() }))
            .to_vec()
    }

    fn one(text: &str, language: &str) -> String {
        ass((1280, 720), &[(1.5, 3723.456, text.to_string())], &fonts(), language, AssStyle::Caption)
    }

    #[test]
    fn wrap_keeps_latin_words_and_splits_only_overlong_ones() {
        assert_eq!(wrap("the quick brown fox", 10), ["the quick", "brown fox"]);
        assert_eq!(wrap("abcdefghij kl", 4), ["abcd", "efgh", "ij", "kl"]);
        assert_eq!(wrap("a\nb", 10), ["a", "b"]);
        assert!(wrap("  ", 10).is_empty());
    }

    #[test]
    fn wrap_breaks_cjk_and_thai_without_spaces() {
        for text in ["今日は録画の不具合を再現します。", "สวัสดีครับวันนี้เราจะทดสอบการบันทึกหน้าจอ", "이것은화면녹화테스트입니다"] {
            let lines = wrap(text, 8);
            assert!(lines.len() > 1);
            for line in &lines {
                assert!(cells(line) <= 8, "{line}");
                let first = line.chars().next().unwrap();
                assert!(!matches!(first, '\u{0e31}' | '\u{0e33}'..='\u{0e3a}' | '\u{0e47}'..='\u{0e4e}'), "{line}");
                assert!(!matches!(first, '。' | '、'), "{line}");
                assert!(!matches!(line.chars().last().unwrap(), '\u{0e40}'..='\u{0e44}'), "{line}");
            }
            assert_eq!(lines.concat(), text);
        }
    }

    #[test]
    fn user_text_cannot_inject_ass() {
        let out = one("{\\fs200}", "en");
        assert!(out.contains("\\{\\\u{2060}fs200\\}"), "{out}");
        assert!(!out.contains("{\\fs200"));
        // A newline cannot start another event.
        let out = one("a\r\nDialogue: x", "en");
        assert_eq!(out.matches("\nDialogue: ").count(), 1, "{out}");
    }

    #[test]
    fn each_run_names_its_font() {
        let out = one("Lỗi ครับ 再現", "ja");
        assert!(out.contains("{\\fnNoto Sans}Lỗi {\\fnNoto Sans Thai}ครับ {\\fnNoto Sans CJK JP}再現"), "{out}");
    }

    #[test]
    fn header_and_times() {
        let out = one("hi", "ja");
        assert!(out.contains("PlayResX: 1280\nPlayResY: 720\n"), "{out}");
        assert!(out.contains("Language: ja\n"));
        assert!(out.contains("Dialogue: 0,0:00:01.50,1:02:03.46,Default,"), "{out}");
        assert!(out.contains("Style: Default,Noto Sans,"));
        let intro = ass((1280, 720), &[], &fonts(), "", AssStyle::Intro);
        assert!(!intro.contains("Language:"));
        assert_ne!(intro, ass((1280, 720), &[], &fonts(), "", AssStyle::Caption));
    }

    fn media(width: u32, height: u32, acodec: Option<&str>) -> MediaInfo {
        MediaInfo {
            duration_s: 20.0,
            width,
            height,
            fps: 60.0,
            fps_num: 60,
            fps_den: 1,
            pix_fmt: "yuv420p".into(),
            vcodec: "h264".into(),
            acodec: acodec.map(String::from),
            bit_rate: None,
            size_bytes: 1,
        }
    }

    fn graph(args: &[String]) -> &str {
        let i = args.iter().position(|a| a == "-filter_complex").expect("a graph");
        &args[i + 1]
    }

    #[test]
    fn one_graph_does_intro_captions_and_scale() {
        let info = media(1920, 1080, Some("aac"));
        let e = Encode {
            source: Path::new("in.mp4"),
            info: &info,
            budget: Some(Budget { video_bps: 500_000, audio_bps: 64_000, height: 720, fps: 30 }),
            intro_ass: Some(Path::new("j/intro.ass")),
            caption_ass: Some(Path::new("j/it's.ass")),
            soft_srt: Some(Path::new("j/cues.srt")),
            fonts_dir: Path::new("j/fonts"),
            encoder: "libx264",
        };
        let args = encode_args(&e, Path::new("out.part.mp4"));
        let g = graph(&args);
        for part in [
            "[0:v:0]scale=1280:720,fps=30,setsar=1,ass='j/it\\'\\''s.ass':fontsdir='j/fonts',format=yuv420p[main]",
            "color=c=black:s=1280x720:r=30:d=3,setsar=1,ass='j/intro.ass':fontsdir='j/fonts',format=yuv420p[intro]",
            "anullsrc=",
            "[intro][ia][main][ma]concat=n=2:v=1:a=1[v][a]",
        ] {
            assert!(g.contains(part), "{part} missing from {g}");
        }
        let line = args.join(" ");
        for part in ["-n ", "-i in.mp4 -i j/cues.srt", "-map [v] -map [a] -map 1:0", "-c:s mov_text", "-b:v 500000", "-b:a 64000"] {
            assert!(line.contains(part), "{part} missing from {line}");
        }
        assert_eq!(args.last().map(String::as_str), Some("out.part.mp4"));
    }

    #[test]
    fn no_audio_has_no_audio_graph() {
        let info = media(1281, 721, None);
        let e = Encode {
            source: Path::new("in.mp4"),
            info: &info,
            budget: None,
            intro_ass: Some(Path::new("intro.ass")),
            caption_ass: None,
            soft_srt: None,
            fonts_dir: Path::new("fonts"),
            encoder: "libx264",
        };
        let args = encode_args(&e, Path::new("o.mp4"));
        let g = graph(&args);
        assert!(g.contains("scale=1280:720,fps=60/1,"), "{g}");
        assert!(g.contains("[intro][main]concat=n=2:v=1:a=0[v]"), "{g}");
        assert!(!g.contains("anullsrc") && !g.contains(":a:"), "{g}");
        let line = args.join(" ");
        assert!(line.contains("-an") && line.contains("-crf 25") && !line.contains("-c:a"), "{line}");

        // no card: no concat, the sound is mapped as it is
        let info = media(640, 480, Some("aac"));
        let plain = Encode { info: &info, intro_ass: None, encoder: "libopenh264", ..e };
        let args = encode_args(&plain, Path::new("o.mp4"));
        assert!(!graph(&args).contains("concat"), "{}", graph(&args));
        let line = args.join(" ");
        assert!(line.contains("-map [v] -map 0:a:0") && line.contains("-c:a aac") && line.contains("-b:v "), "{line}");
    }

    #[test]
    fn parse_srt_reads_cues() {
        let srt = "\u{feff}1\r\n00:00:01,500 --> 00:00:02,000\r\nfirst\r\nsecond\r\n\r\n2\r\nbroken\r\n\r\n3\r\n01:02:03,004 --> 01:02:04,000\r\nlast\r\n";
        assert_eq!(parse_srt(srt), vec![(1.5, 2.0, "first\nsecond".to_string()), (3723.004, 3724.0, "last".to_string())]);
    }

    #[test]
    fn shift_adds_three_seconds() {
        let out = shift_srt("1\n00:00:59,000 --> 00:00:59,500\nhello\n", INTRO_S);
        assert_eq!(out, "1\n00:01:02,000 --> 00:01:02,500\nhello\n\n");
    }

    #[test]
    fn intro_lines_omit_blanks() {
        assert!(intro_lines(&Meta { ticket: "  ".into(), ..Meta::default() }).is_empty());
        let meta = Meta { ticket: " AB-1 ".into(), build: "7.2".into(), verdict: Some(Verdict::Fail), note: "n".into() };
        assert_eq!(intro_lines(&meta), ["AB-1", "Build: 7.2", "Result: Fail"]);
        let meta = Meta { verdict: Some(Verdict::Pass), ..Meta::default() };
        assert_eq!(intro_lines(&meta), ["Result: Pass"]);
    }
}
