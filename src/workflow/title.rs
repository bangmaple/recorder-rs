//! Caption and title-card text: line wrapping and the ASS file the `ass` filter burns in.

use std::fmt::Write as _;

use unicode_segmentation::UnicodeSegmentation;

use super::fonts::{is_wide, scripts_of, Font, Script};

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
}
