//! Text overlay sanitising and layout (T4).

use crate::control::names::is_invisible;
use crate::settings::MAX_OVERLAY_CHARS;
use unicode_segmentation::UnicodeSegmentation;

fn is_pictographic(c: char) -> bool {
    matches!(c, '\u{203C}'..='\u{3299}' | '\u{1F000}'..='\u{1FAFF}')
}

/// User overlay text: invisible/bidi/control chars removed (newline and tab become one space), trimmed, capped by
/// grapheme cluster. Unlike names, a ZWJ between two emoji and one VS16 after a symbol are kept so emoji sequences survive.
pub fn sanitize_overlay(s: &str) -> String {
    let cs: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut prev: Option<char> = None; // last kept char
    for (i, &c) in cs.iter().enumerate() {
        let keep = match c {
            '\n' | '\r' | '\t' => {
                out.push(' ');
                prev = Some(' ');
                continue;
            }
            '\u{200D}' => prev.is_some_and(is_pictographic) && cs.get(i + 1).is_some_and(|n| is_pictographic(*n)),
            '\u{FE0F}' => prev.is_some_and(is_pictographic),
            _ => !is_invisible(c),
        };
        if keep {
            out.push(c);
            prev = Some(c);
        }
    }
    let mut chars = 0;
    let kept = out.trim().graphemes(true).take(MAX_OVERLAY_CHARS).take_while(|g| {
        chars += g.chars().count();
        chars <= MAX_OVERLAY_CHARS * 4 // zalgo: one cluster can hold unlimited combining marks
    });
    kept.collect::<String>().trim().to_string()
}

/// Characters the user sees (grapheme clusters): the unit of the cap, and of Slint's `character-count`.
pub fn grapheme_count(s: &str) -> usize {
    s.graphemes(true).count()
}

/// Arabic, Hebrew and their presentation forms: the line then gets right-to-left reading order.
pub fn has_rtl(s: &str) -> bool {
    s.chars().any(|c| matches!(c, '\u{0590}'..='\u{08FF}' | '\u{FB1D}'..='\u{FDFF}' | '\u{FE70}'..='\u{FEFF}'))
}

/// The line drawn: `Live · 14:03:09`, or just the time when the text is empty.
pub fn with_clock(text: &str, now: chrono::NaiveTime, clock: bool) -> String {
    use chrono::Timelike;
    if !clock {
        return text.to_string();
    }
    let t = format!("{:02}:{:02}:{:02}", now.hour(), now.minute(), now.second());
    if text.is_empty() { t } else { format!("{text} · {t}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_overlay_cases() {
        for (i, want) in [("a\u{202E}b", "ab"), ("a\u{200B}b", "ab"), ("a\u{E0041}b", "ab"), ("a\nb", "a b"), ("  x  ", "x"), ("a\tb", "a b")] {
            assert_eq!(sanitize_overlay(i), want, "{i:?}");
        }
        assert_eq!(sanitize_overlay(&"x".repeat(500)).chars().count(), 120);
        assert_eq!(sanitize_overlay(&"é".repeat(500)).chars().count(), 120, "by char, not byte");
    }

    #[test]
    fn zwj_and_vs16_survive_inside_emoji_but_stray_invisibles_do_not() {
        let family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}";
        let heart = "\u{2764}\u{FE0F}";
        assert_eq!(sanitize_overlay(family), family, "ZWJ between emoji kept");
        assert_eq!(sanitize_overlay(heart), heart, "VS16 after a symbol kept");
        assert_eq!(sanitize_overlay("\u{200D}a\u{200D}"), "a", "ZWJ with no emoji on both sides dropped");
        assert_eq!(sanitize_overlay("a\u{FE0F}\u{FE0E}b"), "ab", "VS on a letter, and VS15, dropped");
        assert_eq!(sanitize_overlay("\u{2764}\u{FE0F}\u{FE0F}"), heart, "one VS16 only");
        assert_eq!(sanitize_overlay("a\u{202E}\u{200D}\u{200B}b"), "ab", "bidi and zero-width still stripped");
    }

    #[test]
    fn cap_never_splits_a_cluster() {
        let family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}";
        for cluster in [family, "\u{1F1FB}\u{1F1F3}", "e\u{301}", "\u{2764}\u{FE0F}"] {
            let s = format!("{}{cluster}tail", "x".repeat(MAX_OVERLAY_CHARS - 1));
            let out = sanitize_overlay(&s);
            assert!(out.ends_with(&format!("{cluster}t")) || out.ends_with(cluster), "{cluster:?}");
            assert_eq!(grapheme_count(&out), MAX_OVERLAY_CHARS, "{cluster:?}");
            let s = format!("{}{cluster}", "x".repeat(MAX_OVERLAY_CHARS));
            assert_eq!(sanitize_overlay(&s), "x".repeat(MAX_OVERLAY_CHARS), "cluster past the cap dropped whole");
        }
        let e = "e\u{301}".repeat(MAX_OVERLAY_CHARS + 5);
        assert_eq!(sanitize_overlay(&e).chars().count(), 2 * MAX_OVERLAY_CHARS, "decomposed letters count once each");
    }

    #[test]
    fn zalgo_text_is_capped_by_total_chars() {
        let z = format!("ab{}", "\u{301}".repeat(5000));
        assert_eq!(sanitize_overlay(&z), "a", "a cluster past the char budget is dropped whole");
        let many = "e\u{301}\u{302}\u{303}".repeat(MAX_OVERLAY_CHARS);
        assert!(sanitize_overlay(&many).chars().count() <= MAX_OVERLAY_CHARS * 4);
    }

    #[test]
    fn trailing_space_at_the_cap_is_trimmed() {
        let s = format!("{} y", "x".repeat(MAX_OVERLAY_CHARS - 1));
        assert_eq!(sanitize_overlay(&s), "x".repeat(MAX_OVERLAY_CHARS - 1));
    }

    #[test]
    fn rtl_detection() {
        assert!(has_rtl("Live · مرحبا") && has_rtl("שלום"));
        assert!(!has_rtl("Live · Xin chào · 你好 · 🙂"));
    }

    #[test]
    fn with_clock_format() {
        let t = chrono::NaiveTime::from_hms_opt(14, 3, 9).unwrap();
        assert_eq!(with_clock("Live", t, true), "Live · 14:03:09");
        assert_eq!(with_clock("", t, true), "14:03:09");
        assert_eq!(with_clock("Live", t, false), "Live");
    }
}
