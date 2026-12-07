//! UI language preference of the OS, and the CJK font per language.
use crate::i18n::Lang;

/// The user's preferred UI languages, best first, as BCP 47-ish tags (`"fr-FR"`); empty when unknown.
pub fn ui_languages() -> Vec<String> {
    imp::ui_languages()
}

/// `Window.default-font-family` for the CJK languages (empty for the others: the default font covers them).
pub fn cjk_font(l: Lang) -> &'static str {
    imp::cjk_font(l)
}

/// The exact locale names `C` and `POSIX`: "no translation". Like gettext, `C.UTF-8` is not one of them (a real locale:
/// `LANGUAGE` still applies), but it names no language either, see `normalize`.
fn is_c(raw: &str) -> bool {
    matches!(raw, "C" | "POSIX")
}

/// Longest environment value looked at: anything longer is treated as unset.
const MAX_VALUE: usize = 256;

/// `fr_FR.UTF-8@euro` -> `fr-FR`; `None` for `C`/`POSIX` (also with a codeset) and for anything that is not a language tag.
fn normalize(raw: &str) -> Option<String> {
    let base = raw.split(['.', '@']).next().unwrap_or("");
    if base.is_empty() || is_c(base) {
        return None;
    }
    base.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-').then(|| base.replace('_', "-"))
}

/// The language list a Unix process would get from gettext: the locale name is the first non-empty of `LC_ALL`,
/// `LC_MESSAGES`, `LANG`; the C/POSIX locale means "no translation" and makes gettext ignore `LANGUAGE`; otherwise a
/// non-empty `LANGUAGE` (colon-separated, a `C` entry ends the list) replaces the locale name; a value over 256 bytes counts as unset. Deviation: with no
/// locale variable at all `LANGUAGE` is still honoured (gettext would treat that as C), because a lone `LANGUAGE`
/// is a deliberate choice. Codeset and modifier are stripped, `_` becomes `-`.
pub fn parse_unix_locale(var: &dyn Fn(&str) -> Option<String>) -> Vec<String> {
    let get = |k: &str| var(k).filter(|v| !v.is_empty() && v.len() <= MAX_VALUE);
    let locale = ["LC_ALL", "LC_MESSAGES", "LANG"].into_iter().find_map(get);
    if locale.as_deref().is_some_and(is_c) {
        return Vec::new();
    }
    if let Some(list) = get("LANGUAGE") {
        let mut out = Vec::new();
        for entry in list.split(':').filter(|e| !e.is_empty()) {
            if is_c(entry) {
                break;
            }
            out.extend(normalize(entry));
        }
        return out;
    }
    locale.as_deref().and_then(normalize).into_iter().collect()
}

#[cfg(windows)]
mod imp {
    use crate::i18n::Lang;

    /// `GetUserPreferredUILanguages(MUI_LANGUAGE_NAME)`, e.g. `["fr-FR", "en-US"]`; empty on failure.
    pub fn ui_languages() -> Vec<String> {
        use windows::Win32::Globalization::{GetUserPreferredUILanguages, MUI_LANGUAGE_NAME};
        // the list can change between the size call and the fill call: retry once
        for _ in 0..2 {
            let (mut count, mut len) = (0u32, 0u32);
            if unsafe { GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, None, &mut len) }.is_err() || len == 0 {
                return Vec::new();
            }
            let mut buf = vec![0u16; len as usize];
            if unsafe { GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, Some(windows::core::PWSTR(buf.as_mut_ptr())), &mut len) }
                .is_ok()
            {
                // a double-NUL-terminated list of NUL-separated names
                return buf.split(|&c| c == 0).filter(|s| !s.is_empty()).map(String::from_utf16_lossy).collect();
            }
        }
        Vec::new()
    }

    pub fn cjk_font(l: Lang) -> &'static str {
        ["", "", "", "Microsoft YaHei UI", "Yu Gothic UI"][l as usize]
    }
}

#[cfg(not(windows))]
mod imp {
    use crate::i18n::Lang;

    /// Environment first; on macOS (GUI apps have no `LANG`) the `AppleLanguages` default when the environment says nothing.
    pub fn ui_languages() -> Vec<String> {
        let env = env_languages();
        if env.is_empty() && cfg!(target_os = "macos") {
            return crate::platform::macos::apple_languages();
        }
        env
    }

    fn env_languages() -> Vec<String> {
        super::parse_unix_locale(&|k| std::env::var_os(k).map(|v| v.to_string_lossy().into_owned()))
    }

    pub fn cjk_font(l: Lang) -> &'static str {
        let (zh, ja) = if cfg!(target_os = "macos") { ("PingFang SC", "Hiragino Sans") } else { ("Noto Sans CJK SC", "Noto Sans CJK JP") };
        ["", "", "", zh, ja][l as usize]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())
    }
    fn parse(pairs: &[(&str, &str)]) -> Vec<String> {
        parse_unix_locale(&env(pairs))
    }

    #[test]
    fn parse_language_list_in_order() {
        assert_eq!(parse(&[("LANGUAGE", "fr:en"), ("LANG", "en_US.UTF-8")]), ["fr", "en"]);
        assert_eq!(parse(&[("LANGUAGE", "de_AT:de:en_GB")]), ["de-AT", "de", "en-GB"]);
        assert_eq!(parse(&[("LANGUAGE", "fr::en")]), ["fr", "en"], "empty entries are skipped");
        // `LANGUAGE` wins over every locale variable (GNU gettext) as long as the locale is not C/POSIX
        assert_eq!(parse(&[("LANGUAGE", "ja"), ("LC_ALL", "fr_FR.UTF-8"), ("LC_MESSAGES", "de_DE"), ("LANG", "vi_VN")]), ["ja"]);
        // honoured when no locale variable is set at all (lenient: gettext would treat that as C)
        assert_eq!(parse(&[("LANGUAGE", "fr:en")]), ["fr", "en"]);
        // LC_ALL > LC_MESSAGES > LANG
        assert_eq!(parse(&[("LC_ALL", "de_DE.UTF-8"), ("LC_MESSAGES", "fr_FR"), ("LANG", "vi_VN")]), ["de-DE"]);
        assert_eq!(parse(&[("LC_MESSAGES", "fr_FR"), ("LANG", "vi_VN")]), ["fr-FR"]);
        assert_eq!(parse(&[("LANG", "vi_VN")]), ["vi-VN"]);
        assert!(parse(&[]).is_empty());
    }

    #[test]
    fn strips_codeset_and_modifier() {
        assert_eq!(parse(&[("LANG", "vi_VN.UTF-8@x")]), ["vi-VN"]);
        assert_eq!(parse(&[("LANG", "fr_FR.UTF-8")]), ["fr-FR"]);
        assert_eq!(parse(&[("LANG", "sr@latin")]), ["sr"]);
        assert_eq!(parse(&[("LANGUAGE", "zh_CN.GB2312:ja_JP.eucJP@x")]), ["zh-CN", "ja-JP"]);
        // not a language tag: dropped rather than passed on
        assert!(parse(&[("LANG", "../etc")]).is_empty());
        assert!(parse(&[("LANG", ".UTF-8")]).is_empty());
    }

    #[test]
    fn c_and_posix_are_empty() {
        assert!(parse(&[("LANG", "C")]).is_empty());
        assert!(parse(&[("LANG", "POSIX")]).is_empty());
        assert!(parse(&[("LANG", "C.UTF-8")]).is_empty());
        assert!(parse(&[("LANG", "POSIX.UTF-8")]).is_empty());
        assert!(parse(&[("LANG", "C@x")]).is_empty());
        assert!(parse(&[("LC_ALL", "C"), ("LANG", "fr_FR.UTF-8")]).is_empty(), "LC_ALL=C wins over LANG");
        // the C locale makes gettext ignore LANGUAGE
        assert!(parse(&[("LANGUAGE", "fr:en"), ("LANG", "C")]).is_empty());
        assert!(parse(&[("LANGUAGE", "fr"), ("LC_ALL", "POSIX"), ("LANG", "fr_FR")]).is_empty());
        // `C` inside LANGUAGE ends the list: nothing after it is translated
        assert_eq!(parse(&[("LANGUAGE", "fr:C:de"), ("LANG", "en_US")]), ["fr"]);
    }

    #[test]
    fn only_the_exact_c_locale_name_disables_language() {
        // like gettext: `C.UTF-8` is a real locale, so `LANGUAGE` still applies
        assert_eq!(parse(&[("LANGUAGE", "fr"), ("LANG", "C.UTF-8")]), ["fr"]);
        assert_eq!(parse(&[("LANGUAGE", "fr:de"), ("LC_ALL", "C.UTF-8")]), ["fr", "de"]);
        // and the exact names still do
        assert!(parse(&[("LANGUAGE", "fr"), ("LANG", "C")]).is_empty());
        assert!(parse(&[("LANGUAGE", "fr"), ("LANG", "POSIX")]).is_empty());
        // a `C.UTF-8` entry inside LANGUAGE is not a language: skipped, the list goes on
        assert_eq!(parse(&[("LANGUAGE", "C.UTF-8:fr"), ("LANG", "en_US")]), ["fr"]);
    }

    #[test]
    fn values_longer_than_256_bytes_are_ignored() {
        let long = "x".repeat(257);
        assert!(parse(&[("LANG", &long)]).is_empty());
        assert_eq!(parse(&[("LANGUAGE", &long), ("LANG", "fr_FR")]), ["fr-FR"], "an oversize LANGUAGE is unset, not truncated");
        let ok = format!("{}_FR", "a".repeat(250));
        assert_eq!(parse(&[("LANG", &ok)]), [ok.replace('_', "-")]);
        // an oversize LC_ALL counts as unset: the next variable decides
        assert_eq!(parse(&[("LC_ALL", &long), ("LANG", "fr_FR")]), ["fr-FR"]);
    }

    #[test]
    fn empty_lc_all_falls_through() {
        assert_eq!(parse(&[("LC_ALL", ""), ("LANG", "fr_FR.UTF-8")]), ["fr-FR"]);
        assert_eq!(parse(&[("LC_ALL", ""), ("LC_MESSAGES", ""), ("LANG", "ja_JP.UTF-8")]), ["ja-JP"]);
        assert_eq!(parse(&[("LANGUAGE", ""), ("LANG", "vi_VN")]), ["vi-VN"], "empty LANGUAGE is unset");
        assert!(parse(&[("LC_ALL", ""), ("LANG", "")]).is_empty());
    }

    #[test]
    fn cjk_font_only_for_cjk() {
        use crate::i18n::Lang;
        for l in [Lang::En, Lang::Vi, Lang::Fr] {
            assert_eq!(cjk_font(l), "");
        }
        assert!(!cjk_font(Lang::ZhCn).is_empty() && !cjk_font(Lang::Ja).is_empty());
        assert_ne!(cjk_font(Lang::ZhCn), cjk_font(Lang::Ja));
        if cfg!(windows) {
            assert_eq!((cjk_font(Lang::ZhCn), cjk_font(Lang::Ja)), ("Microsoft YaHei UI", "Yu Gothic UI"));
        } else if cfg!(target_os = "macos") {
            assert_eq!((cjk_font(Lang::ZhCn), cjk_font(Lang::Ja)), ("PingFang SC", "Hiragino Sans"));
        } else {
            assert_eq!((cjk_font(Lang::ZhCn), cjk_font(Lang::Ja)), ("Noto Sans CJK SC", "Noto Sans CJK JP"));
        }
    }
}
