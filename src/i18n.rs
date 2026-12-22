//! Rust-side UI strings: the current language and a catalog generated at build time from the `.po` files
//! (`msgctxt "rs"` entries). Protocol text (pipe, MCP, logs, file names) never goes through here.

use crate::settings::LanguagePref;
use std::borrow::Cow;
use std::fmt::Display;
use std::sync::atomic::{AtomicU8, Ordering};

include!(concat!(env!("OUT_DIR"), "/catalog.rs"));

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    En = 0,
    Vi = 1,
    Fr = 2,
    ZhCn = 3,
    Ja = 4,
}

static CURRENT: AtomicU8 = AtomicU8::new(Lang::En as u8);

pub fn set_lang(l: Lang) {
    CURRENT.store(l as u8, Ordering::Relaxed);
}

pub fn lang() -> Lang {
    match CURRENT.load(Ordering::Relaxed) {
        1 => Lang::Vi,
        2 => Lang::Fr,
        3 => Lang::ZhCn,
        4 => Lang::Ja,
        _ => Lang::En,
    }
}

/// The setting, else the first Windows display language (not the regional format); unsupported → English.
pub fn resolve(pref: LanguagePref, os_ui_langs: &[String]) -> Lang {
    match pref {
        LanguagePref::En => Lang::En,
        LanguagePref::Vi => Lang::Vi,
        LanguagePref::Fr => Lang::Fr,
        LanguagePref::ZhCn => Lang::ZhCn,
        LanguagePref::Ja => Lang::Ja,
        LanguagePref::System => {
            let first = os_ui_langs.first().map(|s| s.to_ascii_lowercase()).unwrap_or_default();
            let primary = first.split(['-', '_']).next().unwrap_or("");
            match primary {
                "vi" => Lang::Vi,
                "fr" => Lang::Fr,
                // Traditional-script users get Simplified too (no zh_TW catalog).
                "zh" => Lang::ZhCn,
                "ja" => Lang::Ja,
                _ => Lang::En,
            }
        }
    }
}

/// The OS's preferred UI languages, e.g. `["fr-FR", "en-US"]`; empty on failure (see `platform::locale`).
pub fn os_ui_languages() -> Vec<String> {
    crate::platform::locale::ui_languages()
}

/// The bundled-translation folder name for `slint::select_bundled_translation` (`""` = English).
pub fn slint_code(l: Lang) -> &'static str {
    ["", "vi", "fr", "zh_CN", "ja"][l as usize]
}

/// `Window.default-font-family` per language: CJK picks the font so Han characters use the right shapes.
pub fn font_for(l: Lang) -> &'static str {
    crate::platform::locale::cjk_font(l)
}

fn lookup(msgid: &str, l: Lang) -> Option<&'static str> {
    if l == Lang::En {
        return None;
    }
    let i = CATALOG.binary_search_by(|(id, _)| (*id).cmp(msgid)).ok()?;
    Some(CATALOG[i].1[l as usize - 1]).filter(|s| !s.is_empty())
}

/// The translation of `msgid` (context `rs`) in the current language; English when missing.
pub fn tr(msgid: &'static str) -> Cow<'static, str> {
    Cow::Borrowed(lookup(msgid, lang()).unwrap_or(msgid))
}

fn fill(template: &str, args: &[&dyn Display]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        match after.find('}').and_then(|close| Some((close, after[..close].parse::<usize>().ok()?))) {
            Some((close, n)) if n < args.len() => {
                out.push_str(&args[n].to_string());
                rest = &after[close + 1..];
            }
            _ => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// `tr` with positional `{0}`, `{1}`… arguments (translations may reorder them).
pub fn trf(msgid: &'static str, args: &[&dyn Display]) -> String {
    fill(&tr(msgid), args)
}

/// Plural form index: en `n != 1`, fr `n > 1`, vi/zh/ja one form.
pub fn plural_index(l: Lang, n: u64) -> usize {
    match l {
        Lang::En => (n != 1) as usize,
        Lang::Fr => (n > 1) as usize,
        Lang::Vi | Lang::ZhCn | Lang::Ja => 0,
    }
}

/// Plural-aware `trf`, keyed by the English singular.
pub fn trn(singular: &'static str, plural: &'static str, n: u64, args: &[&dyn Display]) -> String {
    let l = lang();
    let idx = plural_index(l, n);
    let english = if plural_index(Lang::En, n) == 0 { singular } else { plural };
    let t = (l != Lang::En)
        .then(|| PLURALS.binary_search_by(|(id, _)| (*id).cmp(singular)).ok())
        .flatten()
        .map(|i| PLURALS[i].1[l as usize - 1][idx])
        .filter(|s| !s.is_empty())
        .unwrap_or(english);
    fill(t, args)
}

/// Translates `s` only if it is exactly a catalog msgid (engine/OS text and protocol constants shown on screen).
pub fn tr_known(s: &str) -> Cow<'_, str> {
    lookup(s, lang()).map_or(Cow::Borrowed(s), Cow::Borrowed)
}

/// `x` with `places` decimals and the language's decimal separator (`,` for fr/vi).
pub fn decimal(x: f64, places: usize) -> String {
    let s = format!("{x:.places$}");
    if matches!(lang(), Lang::Fr | Lang::Vi) { s.replace('.', ",") } else { s }
}

/// Megabytes with one decimal: `2.0 MB`, fr `2,0 Mo`.
pub fn fmt_mb(bytes: u64) -> String {
    format!("{} {}", decimal(bytes as f64 / 1_048_576.0, 1), tr("MB"))
}

/// A composed line (`message · note · note`): each catalogued part translated, the rest (paths, numbers) kept.
pub fn tr_parts(s: &str) -> String {
    s.split(" \u{b7} ").map(|p| tr_known(p).into_owned()).collect::<Vec<_>>().join(" \u{b7} ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// `CURRENT` is process-wide: tests that set it run one at a time.
    static LOCK: Mutex<()> = Mutex::new(());
    fn with_lang<R>(l: Lang, f: impl FnOnce() -> R) -> R {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        set_lang(l);
        let r = f();
        set_lang(Lang::En);
        r
    }

    fn os(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn resolve_language_table() {
        let sys = LanguagePref::System;
        assert_eq!(resolve(sys, &os(&["vi-VN"])), Lang::Vi);
        assert_eq!(resolve(sys, &os(&["fr-CA"])), Lang::Fr);
        assert_eq!(resolve(sys, &os(&["zh-TW"])), Lang::ZhCn);
        assert_eq!(resolve(sys, &os(&["zh-Hans-CN"])), Lang::ZhCn);
        assert_eq!(resolve(sys, &os(&["ja-JP"])), Lang::Ja);
        assert_eq!(resolve(sys, &os(&["de-DE", "fr-FR"])), Lang::En, "first entry only");
        assert_eq!(resolve(sys, &[]), Lang::En);
        assert_eq!(resolve(LanguagePref::Fr, &os(&["ja-JP"])), Lang::Fr, "the setting ignores the OS");
        assert_eq!(resolve(LanguagePref::En, &os(&["vi-VN"])), Lang::En);
    }

    #[test]
    fn slint_codes_and_fonts() {
        assert_eq!(slint_code(Lang::ZhCn), "zh_CN");
        assert_eq!(slint_code(Lang::En), "");
        #[cfg(windows)]
        assert_eq!(font_for(Lang::Ja), "Yu Gothic UI");
        assert!(!font_for(Lang::Ja).is_empty() && !font_for(Lang::ZhCn).is_empty(), "CJK languages name a font");
        assert_eq!(font_for(Lang::Fr), "");
        assert_eq!(font_for(Lang::En), "");
    }

    #[test]
    fn os_languages_come_from_the_facade() {
        use crate::platform::locale::parse_unix_locale;
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |k: &str| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())
        };
        let langs = parse_unix_locale(&env(&[("LANG", "fr_FR.UTF-8"), ("LANGUAGE", "ja_JP:fr")]));
        assert_eq!(langs, ["ja-JP", "fr"], "the facade's list is what `resolve` consumes");
        assert_eq!(resolve(LanguagePref::System, &langs), Lang::Ja);
        assert_eq!(resolve(LanguagePref::System, &parse_unix_locale(&env(&[("LC_ALL", "vi_VN")]))), Lang::Vi);
        assert_eq!(resolve(LanguagePref::System, &parse_unix_locale(&env(&[("LANG", "zh_TW.UTF-8")]))), Lang::ZhCn);
        assert_eq!(resolve(LanguagePref::System, &parse_unix_locale(&env(&[("LANG", "C"), ("LANGUAGE", "fr")]))), Lang::En);
        assert_eq!(resolve(LanguagePref::System, &parse_unix_locale(&env(&[]))), Lang::En);
        // the public entry point is exactly the facade's answer
        assert_eq!(os_ui_languages(), crate::platform::locale::ui_languages());
    }

    #[test]
    fn trf_positional() {
        assert_eq!(fill("{1} {0}", &[&"a", &2]), "2 a");
        assert_eq!(fill("{0}{0} {x} {5} {", &[&"z"]), "zz {x} {5} {");
        assert_eq!(with_lang(Lang::En, || trf("Saved {0} ({1})", &[&"a.mp4", &"1 MB"])), "Saved a.mp4 (1 MB)");
    }

    #[test]
    fn plural_rules() {
        assert_eq!(plural_index(Lang::Fr, 0), 0);
        assert_eq!(plural_index(Lang::Fr, 1), 0);
        assert_eq!(plural_index(Lang::Fr, 2), 1);
        assert_eq!(plural_index(Lang::En, 0), 1);
        assert_eq!(plural_index(Lang::En, 1), 0);
        assert_eq!(plural_index(Lang::Ja, 7), 0);
        let f = |n| with_lang(Lang::En, || trn("{0} file", "{0} files", n, &[&n]));
        assert_eq!((f(1), f(0)), ("1 file".to_string(), "0 files".to_string()));
    }

    #[test]
    fn tr_known_passes_unknown_text_through() {
        with_lang(Lang::Fr, || {
            assert_eq!(tr_known("ffmpeg exited with code 1"), "ffmpeg exited with code 1");
            assert_eq!(tr_known("MB"), "Mo");
        });
    }

    #[test]
    fn tr_parts_translates_each_catalogued_note() {
        with_lang(Lang::Fr, || assert_eq!(tr_parts("C:/a.mp4 \u{b7} MB"), "C:/a.mp4 \u{b7} Mo"));
    }

    #[test]
    fn fmt_mb_per_language() {
        let two = 2 * 1_048_576;
        assert_eq!(with_lang(Lang::En, || fmt_mb(two)), "2.0 MB");
        assert_eq!(with_lang(Lang::Fr, || fmt_mb(two)), "2,0 Mo");
        assert_eq!(with_lang(Lang::Vi, || fmt_mb(two)), "2,0 MB");
        assert_eq!(with_lang(Lang::Ja, || fmt_mb(two)), "2.0 MB");
    }

    #[test]
    fn protocol_constants_stay_english_under_fr() {
        with_lang(Lang::Fr, || {
            assert_eq!(crate::control::BUSY, "Busy: recording, starting/stopping or exporting");
            assert_eq!(lookup(crate::control::BUSY, Lang::Fr), None, "a protocol constant must not be a catalog key");
            let catalogued = CATALOG.iter().any(|(id, _)| *id == crate::control::BUSY);
            assert_eq!(tr_known(crate::control::BUSY) != crate::control::BUSY, catalogued);
        });
    }

    #[test]
    fn catalog_is_sorted_for_binary_search() {
        assert!(CATALOG.windows(2).all(|w| w[0].0 < w[1].0));
        assert!(PLURALS.windows(2).all(|w| w[0].0 < w[1].0));
    }
}
