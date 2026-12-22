//! View-model of the Updates card on the General page: what each flow state shows. Pure, so every state is unit-tested
//! without a window; `ui/pages/general.slint` only draws it.
use super::flow::UpdateView;
use super::verify::host_allowed;

/// Shown on the Install tooltip when the caller gives an empty reason.
pub const BUSY_FALLBACK: &str = "Locked while recording or exporting"; // tr
const NOTES_LINES: usize = 4;
const NOTES_LINE_CHARS: usize = 160;

#[derive(Debug, Clone, PartialEq)]
pub struct CardModel {
    pub text: String,
    /// Plain-text release notes summary (at most 4 lines of 160 chars); "" when none.
    pub notes: String,
    pub notes_url: String,
    /// 0 none, 1 check, 2 download, 3 install
    pub action: i32,
    pub button_text: &'static str,
    pub button_enabled: bool,
    /// Why the button is disabled ("" when enabled).
    pub tooltip: String,
    /// -1 hidden, else 0..=1
    pub progress: f32,
    pub disabled: bool,
    pub cancel: bool,
    pub later: bool,
}

pub fn card_model(v: &UpdateView, busy_reason: Option<&str>) -> CardModel {
    let disabled = v.disabled;
    let action = if disabled { 0 } else { v.action };
    let install_busy = action == 3 && busy_reason.is_some();
    CardModel {
        text: v.text.clone(),
        notes: if disabled { String::new() } else { summarize(&v.notes) },
        notes_url: if disabled { String::new() } else { v.notes_url.clone() },
        action,
        button_text: match action {
            1 => "Check for updates", // tr
            2 => "Download", // tr
            3 => "Install and restart", // tr
            _ => "",
        },
        button_enabled: !install_busy,
        tooltip: match busy_reason {
            Some(r) if install_busy => crate::i18n::tr_known(if r.is_empty() { BUSY_FALLBACK } else { r }).into_owned(),
            _ => String::new(),
        },
        progress: if disabled || v.progress < 0.0 { -1.0 } else { v.progress.min(1.0) },
        disabled,
        cancel: !disabled && v.progress >= 0.0,
        later: action == 2,
    }
}

fn summarize(notes: &str) -> String {
    let mut lines: Vec<String> = notes
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .take(NOTES_LINES + 1)
        .map(|l| if l.chars().count() > NOTES_LINE_CHARS { l.chars().take(NOTES_LINE_CHARS).chain(['\u{2026}']).collect() } else { l.to_string() })
        .collect();
    if lines.len() > NOTES_LINES {
        lines.truncate(NOTES_LINES);
        lines[NOTES_LINES - 1].push('\u{2026}');
    }
    lines.join("\n")
}

/// Release notes link: only a github.com https URL may be opened (the URL comes from a network response).
pub fn notes_url_openable(url: &str) -> bool {
    host_allowed(url, &["github.com"])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::flow::{view, ErrKind, UpdateState as S};

    fn m(s: S, busy: Option<&str>) -> CardModel {
        card_model(&view(&s, "0.1.0"), busy)
    }
    fn avail() -> S {
        S::Available { ver: "0.2.0".into(), notes: "fix\nmore".into(), size: 1, url: "https://github.com/o/r/releases/tag/v0.2.0".into() }
    }

    #[test]
    fn every_state_maps_text_action_button_progress() {
        // (state, text, action, button text, progress, cancel, later)
        let rows: Vec<(S, &str, i32, &str, f32, bool, bool)> = vec![
            (S::Disabled, "Updates: no update source configured", 0, "", -1.0, false, false),
            (S::Idle, "Version 0.1.0", 1, "Check for updates", -1.0, false, false),
            (S::Checking, "Checking for updates\u{2026}", 0, "", -1.0, false, false),
            (S::UpToDate, "Up to date (v0.1.0)", 1, "Check for updates", -1.0, false, false),
            (S::NoRelease, "No releases published yet", 1, "Check for updates", -1.0, false, false),
            (avail(), "Version 0.2.0 available", 2, "Download", -1.0, false, true),
            (S::Downloading { ver: "0.2.0".into(), progress: 40 }, "Downloading 0.2.0\u{2026} 40%", 0, "", 0.4, true, false),
            (S::Ready { ver: "0.2.0".into(), sha: "x".into() }, "Version 0.2.0 ready", 3, "Install and restart", -1.0, false, false),
            (S::Installing, "Installing\u{2026}", 0, "", -1.0, false, false),
            (S::RestartRequired, "Restarting\u{2026}", 0, "", -1.0, false, false),
            (S::Error { message: "Update is too large".into(), kind: ErrKind::Other }, "Update is too large", 1, "Check for updates", -1.0, false, false),
            (S::Cancelled, "Update cancelled", 1, "Check for updates", -1.0, false, false),
        ];
        for (s, text, action, button, progress, cancel, later) in rows {
            let c = m(s.clone(), None);
            assert_eq!(
                (c.text.as_str(), c.action, c.button_text, c.progress, c.cancel, c.later),
                (text, action, button, progress, cancel, later),
                "{s:?}"
            );
            assert!(c.button_enabled, "{s:?}");
            assert_eq!(c.disabled, matches!(s, S::Disabled), "{s:?}");
            assert_eq!(c.tooltip, "", "{s:?}");
        }
    }

    #[test]
    fn busy_disables_only_install_and_explains() {
        let ready = S::Ready { ver: "0.2.0".into(), sha: "x".into() };
        let c = m(ready.clone(), Some("Finish recording first"));
        assert_eq!((c.action, c.button_enabled, c.tooltip.as_str()), (3, false, "Finish recording first"));
        assert_eq!(m(ready, Some("")).tooltip, BUSY_FALLBACK);
        for s in [S::Idle, avail(), S::UpToDate] {
            let c = m(s.clone(), Some("busy"));
            assert!(c.button_enabled && c.tooltip.is_empty(), "{s:?}");
        }
    }

    #[test]
    fn disabled_hides_everything_but_the_text() {
        let mut v = view(&S::Disabled, "0.1.0");
        v.action = 3;
        v.progress = 0.5;
        v.notes = "n".into();
        v.notes_url = "https://github.com/x".into();
        let c = card_model(&v, Some("busy"));
        assert_eq!((c.action, c.button_text, c.progress, c.cancel, c.later, c.notes.as_str(), c.notes_url.as_str()), (0, "", -1.0, false, false, "", ""));
        assert!(c.disabled);
    }

    #[test]
    fn available_carries_notes_and_url() {
        let c = m(avail(), None);
        assert_eq!((c.notes.as_str(), c.notes_url.as_str()), ("fix\nmore", "https://github.com/o/r/releases/tag/v0.2.0"));
    }

    #[test]
    fn notes_are_capped_and_plain() {
        let long = "a".repeat(500);
        let c = card_model(&UpdateView { notes: format!("{long}\n\n  b  \nc\nd\ne\nf"), ..view(&avail(), "0.1.0") }, None);
        let lines: Vec<&str> = c.notes.lines().collect();
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[0].chars().count(), 161);
        assert!(lines[0].ends_with('\u{2026}'));
        assert_eq!(&lines[1..], ["b", "c", "d\u{2026}"]);
        // exactly four lines: no ellipsis; bidi controls are kept as text
        let c = card_model(&UpdateView { notes: "a\nb\nc\nd".into(), ..view(&avail(), "0.1.0") }, None);
        assert_eq!(c.notes, "a\nb\nc\nd");
        let c = card_model(&UpdateView { notes: "a\nb\nc\n\u{202e}x".into(), ..view(&avail(), "0.1.0") }, None);
        assert_eq!(c.notes, "a\nb\nc\n\u{202e}x");
    }

    #[test]
    fn progress_is_clamped() {
        let c = card_model(&UpdateView { progress: 7.0, ..view(&S::Downloading { ver: "v".into(), progress: 100 }, "0.1.0") }, None);
        assert_eq!(c.progress, 1.0);
    }

    #[test]
    fn only_github_https_notes_urls_open() {
        assert!(notes_url_openable("https://github.com/o/r/releases/tag/v1"));
        for bad in [
            "http://github.com/o/r",
            "https://evil.com/",
            "https://github.com.evil.com/",
            "https://evil.com/github.com",
            "https://user@github.com/",
            "https://github.com@evil.com/",
            "file:///C:/Windows/System32/calc.exe",
            "javascript:alert(1)",
            "",
        ] {
            assert!(!notes_url_openable(bad), "{bad}");
        }
    }
}
