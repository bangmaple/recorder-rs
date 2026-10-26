//! Compiled-in baseline dataset (`data/games.json`): what is not a game, and how titles are normalised.
use serde::Deserialize;
use std::sync::OnceLock;

const MAX_TEXT: usize = 8 << 20;
const MAX_LIST: usize = 50_000;
const MAX_STR: usize = 256;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Dataset {
    pub version: u32,
    pub steam_ignore: Vec<u32>,
    pub steam_ignore_prefix: Vec<String>,
    pub epic_ignore_prefix: Vec<String>,
    pub deny_exe: Vec<String>,
    pub edition_suffixes: Vec<String>,
}

#[derive(Deserialize)]
struct Raw {
    schema: u32,
    #[serde(default)]
    version: u32,
    #[serde(default)]
    steam_ignore: Vec<u32>,
    #[serde(default)]
    steam_ignore_prefix: Vec<String>,
    #[serde(default)]
    epic_ignore_prefix: Vec<String>,
    #[serde(default)]
    deny_exe: Vec<String>,
    #[serde(default)]
    edition_suffixes: Vec<String>,
}

fn check(list: &[String]) -> Result<(), String> {
    if list.len() > MAX_LIST {
        return Err("list too long".into());
    }
    if list.iter().any(|s| s.chars().count() > MAX_STR) {
        return Err("string too long".into());
    }
    Ok(())
}

pub fn parse(text: &str) -> Result<Dataset, String> {
    if text.len() > MAX_TEXT {
        return Err("dataset too large".into());
    }
    let r: Raw = serde_json::from_str(text).map_err(|e| format!("bad dataset: {e}"))?;
    if r.schema != 1 {
        return Err("unsupported dataset schema".into());
    }
    if r.steam_ignore.len() > MAX_LIST {
        return Err("list too long".into());
    }
    for l in [&r.steam_ignore_prefix, &r.epic_ignore_prefix, &r.deny_exe, &r.edition_suffixes] {
        check(l)?;
    }
    Ok(Dataset {
        version: r.version,
        steam_ignore: r.steam_ignore,
        steam_ignore_prefix: r.steam_ignore_prefix,
        epic_ignore_prefix: r.epic_ignore_prefix,
        deny_exe: r.deny_exe,
        edition_suffixes: r.edition_suffixes,
    })
}

pub fn baseline() -> &'static Dataset {
    static DS: OnceLock<Dataset> = OnceLock::new();
    DS.get_or_init(|| parse(include_str!("../../data/games.json")).unwrap_or_default())
}

/// `*` matches any run of characters; everything else is literal, ASCII case-insensitive. Iterative, no backtracking blow-up.
fn wild(pat: &str, name: &str) -> bool {
    let (p, n) = (pat.to_ascii_lowercase().into_bytes(), name.to_ascii_lowercase().into_bytes());
    let (mut pi, mut ni, mut star, mut mark) = (0, 0, None, 0);
    while ni < n.len() {
        if pi < p.len() && p[pi] == b'*' {
            star = Some(pi);
            mark = ni;
            pi += 1;
        } else if pi < p.len() && p[pi] == n[ni] {
            pi += 1;
            ni += 1;
        } else if let Some(s) = star {
            mark += 1;
            ni = mark;
            pi = s + 1;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

impl Dataset {
    /// True for exes that are never the game itself (uninstallers, crash handlers, redistributables, anti-cheat setup).
    pub fn exe_denied(&self, name: &str) -> bool {
        self.deny_exe.iter().any(|p| wild(p, name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn baseline_dataset_parses_and_denies_known_exes() {
        let ds = baseline();
        assert_eq!(ds.version, 20261027);
        assert_eq!(ds.steam_ignore, vec![228980]);
        for n in ["unins000.exe", "UnityCrashHandler64.exe", "vc_redist.x64.exe", "EasyAntiCheat_EOS_Setup.exe", "BEService_x64.exe", "CrashReportClient.exe", "dxsetup.exe"] {
            assert!(ds.exe_denied(n), "{n}");
        }
        for n in ["portal2.exe", "Game.exe", "x-win64-shipping.exe", "unins.txt"] {
            assert!(!ds.exe_denied(n), "{n}");
        }
    }

    #[test]
    fn dataset_rejects_wrong_schema_and_long_strings() {
        assert!(parse(r#"{"schema":2}"#).is_err());
        assert!(parse(r#"{"version":1}"#).is_err());
        assert!(parse("not json").is_err());
        let long = format!(r#"{{"schema":1,"deny_exe":["{}"]}}"#, "a".repeat(257));
        assert!(parse(&long).is_err());
        let ok = format!(r#"{{"schema":1,"deny_exe":["{}"],"future_key":[1,2]}}"#, "a".repeat(256));
        assert!(parse(&ok).is_ok());
        let many = format!(r#"{{"schema":1,"steam_ignore":[{}]}}"#, vec!["1"; 50_001].join(","));
        assert!(parse(&many).is_err());
        let many_ok = format!(r#"{{"schema":1,"steam_ignore":[{}]}}"#, vec!["1"; 50_000].join(","));
        assert!(parse(&many_ok).is_ok());
    }

    #[test]
    fn dataset_size_and_string_list_caps() {
        let pad = " ".repeat(MAX_TEXT);
        assert!(parse(&format!("{{\"schema\":1}}{pad}")).is_err());
        let list = |n: usize| format!("{{\"schema\":1,\"deny_exe\":[{}]}}", vec!["\"a\""; n].join(","));
        assert!(parse(&list(50_001)).is_err());
        assert!(parse(&list(50_000)).is_ok());
    }

    #[test]
    fn wildcard_matching_is_literal_apart_from_star() {
        assert!(wild("*setup*.exe", "My_SETUP_x.exe"));
        assert!(!wild("unins*.exe", "xunins.exe"));
        assert!(!wild("a.exe", "aXexe"));
        assert!(wild("*", ""));
        assert!(!wild("a*a*a*a*a*b", &"a".repeat(5000)));
    }
}
