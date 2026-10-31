//! Text overlay sanitising and layout (T4).

use crate::control::names::is_invisible;
use crate::settings::MAX_OVERLAY_CHARS;

/// User overlay text: invisible/bidi/control chars removed (newline and tab become one space), trimmed, capped.
pub fn sanitize_overlay(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if matches!(c, '\n' | '\r' | '\t') {
            out.push(' ');
        } else if !is_invisible(c) {
            out.push(c);
        }
    }
    out.trim().chars().take(MAX_OVERLAY_CHARS).collect()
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
    fn with_clock_format() {
        let t = chrono::NaiveTime::from_hms_opt(14, 3, 9).unwrap();
        assert_eq!(with_clock("Live", t, true), "Live · 14:03:09");
        assert_eq!(with_clock("", t, true), "14:03:09");
        assert_eq!(with_clock("Live", t, false), "Live");
    }
}
