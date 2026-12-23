//! Which font renders which part of a caption. ffmpeg's `ass` filter gets a `fontsdir` holding exactly the files picked
//! here, so no system font provider is relied on for the scripts captions must render.

use std::ops::Range;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Script {
    Latin,
    Japanese,
    Chinese,
    Korean,
    Thai,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Font {
    pub file: PathBuf,
    pub family: String,
}

/// Byte ranges of `text` per font script. `language` (BCP 47 or empty) decides which face Han characters take.
pub fn scripts_of(text: &str, language: &str) -> Vec<(Range<usize>, Script)> {
    let han = han_script(text, language);
    let mut runs: Vec<(Range<usize>, Script)> = Vec::new();
    // Start of leading characters that have no script of their own.
    let mut pending = None;
    for (i, c) in text.char_indices() {
        let end = i + c.len_utf8();
        let Some(script) = script_of(c, han) else {
            match runs.last_mut() {
                Some((r, _)) => r.end = end,
                None => {
                    pending.get_or_insert(i);
                }
            }
            continue;
        };
        match runs.last_mut() {
            Some((r, s)) if *s == script => r.end = end,
            _ => runs.push((pending.take().unwrap_or(i)..end, script)),
        }
    }
    if let Some(start) = pending {
        runs.push((start..text.len(), Script::Latin));
    }
    runs
}

fn han_script(text: &str, language: &str) -> Script {
    match language.get(..2) {
        Some("ja") => Script::Japanese,
        Some("zh") => Script::Chinese,
        Some("ko") => Script::Korean,
        _ if text.chars().any(is_kana) => Script::Japanese,
        _ => Script::Chinese,
    }
}

fn is_kana(c: char) -> bool {
    matches!(c, '\u{3040}'..='\u{30ff}' | '\u{31f0}'..='\u{31ff}' | '\u{ff66}'..='\u{ff9f}')
}

fn is_hangul(c: char) -> bool {
    matches!(c, '\u{1100}'..='\u{11ff}' | '\u{3130}'..='\u{318f}' | '\u{a960}'..='\u{a97f}'
        | '\u{ac00}'..='\u{d7ff}' | '\u{ffa0}'..='\u{ffdc}')
}

/// Han ideographs and the punctuation and full-width forms shared by the CJK fonts.
fn is_han(c: char) -> bool {
    matches!(c, '\u{2e80}'..='\u{303f}' | '\u{3190}'..='\u{31ef}' | '\u{3200}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}'
        | '\u{f900}'..='\u{faff}' | '\u{fe30}'..='\u{fe4f}' | '\u{ff00}'..='\u{ff65}' | '\u{ffe0}'..='\u{ffe6}'
        | '\u{20000}'..='\u{3ffff}')
}

/// Two cells wide in a caption line.
pub(super) fn is_wide(c: char) -> bool {
    is_kana(c) && c < '\u{ff00}' || is_hangul(c) && c < '\u{ffa0}' || is_han(c) && !matches!(c, '\u{ff61}'..='\u{ff65}')
}

/// `None`: the character stays in the run around it (spaces, joiners, combining marks). ASCII digits and punctuation are
/// Latin because the Thai font has none.
fn script_of(c: char, han: Script) -> Option<Script> {
    Some(match c {
        _ if c.is_whitespace() || c.is_control() => return None,
        '\u{0300}'..='\u{036f}' | '\u{200b}'..='\u{200f}' | '\u{2060}' | '\u{3099}' | '\u{309a}' | '\u{fe00}'..='\u{fe0f}' => {
            return None
        }
        '\u{0e00}'..='\u{0e7f}' => Script::Thai,
        _ if is_hangul(c) => Script::Korean,
        _ if is_kana(c) => Script::Japanese,
        _ if is_han(c) => han,
        _ => Script::Latin,
    })
}

/// The first installed font for `script`: the bundled one, then what the OS ships.
pub fn find(script: Script) -> Result<Font, String> {
    let exe = std::env::current_exe().ok();
    let bundle = exe.as_deref().and_then(Path::parent).map(|d| d.join("../share/recorder-rs/fonts"));
    let mut candidates: Vec<(PathBuf, &str)> = Vec::new();
    if let Some(dir) = &bundle {
        let (file, family) = bundled(script);
        candidates.push((dir.join(file), family));
    }
    if cfg!(windows) {
        let dir = PathBuf::from(std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into())).join("Fonts");
        candidates.extend(windows_fonts(script).iter().map(|&(f, family)| (dir.join(f), family)));
    }
    if cfg!(target_os = "macos") {
        candidates.extend(mac_candidates(script));
    }
    if let Some((file, family)) = candidates.into_iter().find(|(f, _)| f.is_file()) {
        return Ok(Font { file, family: family.to_string() });
    }
    if cfg!(all(unix, not(target_os = "macos"))) {
        if let Some(font) = fc_list(script) {
            return Ok(font);
        }
    }
    Err(missing(script))
}

fn bundled(script: Script) -> (&'static str, &'static str) {
    match script {
        Script::Latin => ("NotoSans-Regular.ttf", "Noto Sans"),
        Script::Japanese => ("NotoSansCJK-Regular.ttc", "Noto Sans CJK JP"),
        Script::Chinese => ("NotoSansCJK-Regular.ttc", "Noto Sans CJK SC"),
        Script::Korean => ("NotoSansCJK-Regular.ttc", "Noto Sans CJK KR"),
        Script::Thai => ("NotoSansThai-Regular.ttf", "Noto Sans Thai"),
    }
}

fn windows_fonts(script: Script) -> &'static [(&'static str, &'static str)] {
    match script {
        Script::Latin => &[("segoeui.ttf", "Segoe UI"), ("arial.ttf", "Arial")],
        Script::Japanese => &[("YuGothM.ttc", "Yu Gothic"), ("meiryo.ttc", "Meiryo")],
        Script::Chinese => &[("msyh.ttc", "Microsoft YaHei"), ("simsun.ttc", "SimSun")],
        Script::Korean => &[("malgun.ttf", "Malgun Gothic")],
        Script::Thai => &[("LeelawUI.ttf", "Leelawadee UI"), ("tahoma.ttf", "Tahoma")],
    }
}

fn mac_fonts(script: Script) -> &'static [(&'static str, &'static str)] {
    match script {
        Script::Latin => &[("Helvetica.ttc", "Helvetica"), ("Arial Unicode.ttf", "Arial Unicode MS")],
        // The file of Hiragino Sans has a Japanese name.
        Script::Japanese => &[("ヒラギノ角ゴシック W3.ttc", "Hiragino Sans"), ("Arial Unicode.ttf", "Arial Unicode MS")],
        Script::Chinese => &[("PingFang.ttc", "PingFang SC"), ("STHeiti Light.ttc", "Heiti SC")],
        Script::Korean => &[("AppleSDGothicNeo.ttc", "Apple SD Gothic Neo")],
        Script::Thai => &[("Thonburi.ttc", "Thonburi"), ("ThonburiUI.ttc", ".Thonburi UI")],
    }
}

fn mac_candidates(script: Script) -> Vec<(PathBuf, &'static str)> {
    const DIRS: [&str; 3] = ["/System/Library/Fonts", "/System/Library/Fonts/Supplemental", "/Library/Fonts"];
    // Names outside, folders inside: the order of `mac_fonts` is the preference.
    mac_fonts(script).iter().flat_map(|&(f, family)| DIRS.map(|dir| (Path::new(dir).join(f), family))).collect()
}

fn fc_list(script: Script) -> Option<Font> {
    let lang = match script {
        Script::Latin => "vi",
        Script::Japanese => "ja",
        Script::Chinese => "zh-cn",
        Script::Korean => "ko",
        Script::Thai => "th",
    };
    let out = std::process::Command::new("fc-list")
        .args(["--format", "%{file}\t%{family}\t%{style}\n", &format!(":lang={lang}")])
        .output()
        .ok()?;
    pick(&String::from_utf8_lossy(&out.stdout), script)
}

/// The best line of `fc-list` output: the Noto Sans face of the script, upright Regular, a static file over a variable one.
fn pick(listing: &str, script: Script) -> Option<Font> {
    let wanted = bundled(script).1;
    listing
        .lines()
        .filter_map(|line| {
            let mut fields = line.split('\t');
            let file = fields.next()?;
            let families: Vec<&str> = fields.next()?.split(',').collect();
            let styles: Vec<&str> = fields.next().unwrap_or("").split(',').collect();
            let lower = file.to_ascii_lowercase();
            if ![".ttf", ".otf", ".ttc", ".otc"].iter().any(|e| lower.ends_with(e)) {
                return None;
            }
            let family = *families.iter().find(|f| **f == wanted).unwrap_or(&families[0]);
            let score = (
                family == wanted,
                family.starts_with("Noto Sans") && !family.contains("Mono"),
                !family.contains("Mono"),
                styles.first() == Some(&"Regular"),
                !lower.contains("italic"),
                !lower.contains("-vf") && !lower.contains('['),
            );
            Some((score, std::cmp::Reverse(file), family))
        })
        .max()
        .map(|(_, file, family)| Font { file: PathBuf::from(file.0), family: family.to_string() })
}

fn missing(script: Script) -> String {
    let (name, install) = match script {
        Script::Latin => ("Latin and Vietnamese", "Noto Sans"),
        Script::Japanese => ("Japanese", "Noto Sans CJK"),
        Script::Chinese => ("Chinese", "Noto Sans CJK"),
        Script::Korean => ("Korean", "Noto Sans CJK"),
        Script::Thai => ("Thai", "Noto Sans Thai"),
    };
    format!("No font for {name} text was found. Install {install}.")
}

/// Puts the font of every needed script into `job_dir` (hard link, else copy) and returns the fonts there. ffmpeg reads
/// every file of its `fontsdir`, so `job_dir` should hold fonts only.
pub fn fonts_dir(needed: &[Script], job_dir: &Path) -> Result<Vec<(Script, Font)>, String> {
    let found = needed.iter().map(|&s| Ok((s, find(s)?))).collect::<Result<Vec<_>, String>>()?;
    link_into(found, job_dir)
}

fn link_into(found: Vec<(Script, Font)>, job_dir: &Path) -> Result<Vec<(Script, Font)>, String> {
    let fail = |e: std::io::Error| format!("Could not prepare the caption fonts: {e}");
    std::fs::create_dir_all(job_dir).map_err(fail)?;
    found
        .into_iter()
        .map(|(script, font)| {
            let dest = job_dir.join(font.file.file_name().ok_or_else(|| missing(script))?);
            // One CJK collection serves three scripts.
            if !dest.exists() && std::fs::hard_link(&font.file, &dest).is_err() {
                std::fs::copy(&font.file, &dest).map_err(fail)?;
            }
            Ok((script, Font { file: dest, family: font.family }))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runs(text: &str, language: &str) -> Vec<(String, Script)> {
        scripts_of(text, language).into_iter().map(|(r, s)| (text[r].to_string(), s)).collect()
    }

    #[test]
    fn scripts_split_mixed_text() {
        assert_eq!(
            runs("Lỗi 再現 ครับ 오류", "ja"),
            [
                ("Lỗi ".to_string(), Script::Latin),
                ("再現 ".to_string(), Script::Japanese),
                ("ครับ ".to_string(), Script::Thai),
                ("오류".to_string(), Script::Korean),
            ]
        );
        assert_eq!(runs("ครับ 12!", "th"), [("ครับ ".to_string(), Script::Thai), ("12!".to_string(), Script::Latin)]);
        assert_eq!(runs("  ", ""), [("  ".to_string(), Script::Latin)]);
        assert_eq!(runs(" 오", ""), [(" 오".to_string(), Script::Korean)]);
    }

    #[test]
    fn han_follows_the_language_and_kana_is_japanese() {
        assert_eq!(runs("再現", "zh"), [("再現".to_string(), Script::Chinese)]);
        assert_eq!(runs("再現", "zh-CN")[0].1, Script::Chinese);
        assert_eq!(runs("再現", "")[0].1, Script::Chinese);
        assert_eq!(runs("再現する", "")[0], ("再現する".to_string(), Script::Japanese));
        for language in ["zh", "en", "th"] {
            assert_eq!(runs("する", language)[0].1, Script::Japanese);
        }
    }

    #[test]
    fn fc_list_prefers_the_noto_sans_face() {
        let listing = "/f/NotoSerifCJK.ttc\tNoto Serif CJK JP\tRegular\n\
            /f/NotoSansMonoCJK-VF.ttc\tNoto Sans Mono CJK JP\tRegular\n\
            /f/NotoSansCJK-Black.ttc\tNoto Sans CJK JP,Noto Sans CJK JP Black\tBlack,Regular\n\
            /f/NotoSansCJK-VF.ttc\tNoto Sans CJK JP\tRegular\n\
            /f/NotoSansCJK-Regular.ttc\tNoto Sans CJK JP\tRegular\n\
            /f/k.pcf.gz\tNoto Sans CJK JP\tRegular\n";
        let font = pick(listing, Script::Japanese).unwrap();
        assert_eq!(font, Font { file: "/f/NotoSansCJK-Regular.ttc".into(), family: "Noto Sans CJK JP".into() });
        let other = pick("/f/a.ttf\tSome Font\tRegular\n", Script::Thai).unwrap();
        assert_eq!(other.family, "Some Font");
        assert_eq!(pick("", Script::Thai), None);
    }

    #[test]
    fn fonts_are_linked_once_into_the_job_dir() {
        let root = std::env::temp_dir().join(format!("rr-fonts-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let source = root.join("cjk.ttc");
        std::fs::write(&source, b"font").unwrap();
        let font = Font { file: source.clone(), family: "F".into() };
        let job = root.join("job");
        let got = link_into(vec![(Script::Japanese, font.clone()), (Script::Korean, font)], &job).unwrap();
        assert_eq!(got[0].1.file, job.join("cjk.ttc"));
        assert_eq!(got[1].1.file, job.join("cjk.ttc"));
        assert_eq!(std::fs::read(&got[0].1.file).unwrap(), b"font");
        assert!(source.is_file());
        std::fs::remove_dir_all(root).unwrap();
    }

    /// ThonburiUI.ttc sits in an earlier folder than Thonburi.ttc, but CoreText refuses its family.
    #[test]
    fn mac_prefers_the_font_over_the_folder() {
        let files: Vec<PathBuf> = mac_candidates(Script::Thai).into_iter().map(|c| c.0).collect();
        let at = |f: &str| files.iter().position(|p| p == Path::new(f)).unwrap();
        assert!(at("/System/Library/Fonts/Supplemental/Thonburi.ttc") < at("/System/Library/Fonts/ThonburiUI.ttc"));
    }

    #[test]
    fn a_missing_font_is_named() {
        assert!(missing(Script::Thai).contains("Thai") && missing(Script::Thai).contains("Noto Sans Thai"));
    }
}
