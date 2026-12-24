use super::{Asset, Release, UpdateError, Ver, EXE_ASSET, MAX_EXE, MAX_SIG, SIG_ASSET};
use crate::control::names::is_invisible;
use crate::update::verify::host_allowed;
use crate::update::version::{is_newer, parse_version};
use serde::Deserialize;
use serde_json::Value;

pub const MAX_JSON: usize = 1 << 20;
const MAX_NOTES: usize = 2000;
const SUMS_ASSET: &str = "SHA256SUMS";
const HOSTS: &[&str] = &["github.com"];

#[derive(Deserialize)]
struct Raw {
    tag_name: String,
    html_url: String,
    draft: bool,
    prerelease: bool,
    body: Option<String>,
    assets: Vec<Value>,
}

#[derive(Deserialize)]
struct RawAsset {
    name: String,
    size: u64,
    browser_download_url: String,
    digest: Option<Value>,
}

fn mal(what: &str) -> UpdateError {
    UpdateError::Malformed(what.into())
}

fn digest_ok(d: &str) -> bool {
    d.strip_prefix("sha256:").is_some_and(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn asset(v: Value) -> Result<Asset, UpdateError> {
    let a: RawAsset = serde_json::from_value(v).map_err(|_| mal("asset"))?;
    let cap = if a.name == EXE_ASSET { MAX_EXE } else { MAX_SIG };
    if a.size > cap {
        return Err(UpdateError::TooLarge);
    }
    if !host_allowed(&a.browser_download_url, HOSTS) {
        return Err(UpdateError::BadHost("asset url".into()));
    }
    let digest = match a.digest {
        None | Some(Value::Null) => None,
        Some(Value::String(d)) if digest_ok(&d) => Some(d),
        Some(_) => return Err(UpdateError::BadDigest),
    };
    Ok(Asset { name: a.name, size: a.size, url: a.browser_download_url, digest })
}

fn clean_notes(s: &str) -> String {
    s.chars().filter_map(|c| match c {
        '\n' => Some('\n'),
        '\t' => Some(' '),
        c if is_invisible(c) => None,
        c => Some(c),
    }).take(MAX_NOTES).collect()
}

pub fn parse_release(json: &str) -> Result<Release, UpdateError> {
    if json.len() > MAX_JSON {
        return Err(UpdateError::TooLarge);
    }
    let raw: Raw = serde_json::from_str(json).map_err(|_| mal("release json"))?;
    if raw.draft || raw.prerelease {
        return Err(UpdateError::NoRelease);
    }
    let version = parse_version(&raw.tag_name).ok_or_else(|| mal("tag"))?;
    if !host_allowed(&raw.html_url, HOSTS) {
        return Err(UpdateError::BadHost("release url".into()));
    }
    let mut assets: Vec<Asset> = Vec::new();
    for v in raw.assets {
        if !matches!(v.get("name").and_then(Value::as_str), Some(EXE_ASSET | SIG_ASSET | SUMS_ASSET)) {
            continue;
        }
        let a = asset(v)?;
        if assets.iter().any(|x| x.name == a.name) {
            return Err(mal("duplicate asset"));
        }
        assets.push(a);
    }
    let r = Release {
        tag: raw.tag_name,
        version,
        notes: clean_notes(&raw.body.unwrap_or_default()),
        html_url: raw.html_url,
        prerelease: false,
        draft: false,
        assets,
    };
    pick_assets(&r)?;
    Ok(r)
}

pub fn pick_assets(r: &Release) -> Result<(&Asset, &Asset), UpdateError> {
    let find = |n: &str| r.assets.iter().find(|a| a.name == n).ok_or(UpdateError::NoAsset);
    let (exe, sig) = (find(EXE_ASSET)?, find(SIG_ASSET)?);
    if exe.size > MAX_EXE || sig.size > MAX_SIG {
        return Err(UpdateError::TooLarge);
    }
    Ok((exe, sig))
}

pub fn offer(r: Release, current: Ver) -> Option<Release> {
    (!r.draft && !r.prerelease && is_newer(r.version, current)).then_some(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    macro_rules! fx {
        ($n:literal) => {
            &*Box::leak(include_str!(concat!("../../tests/fixtures/update/", $n, ".json")).replace("recorder-rs.exe", EXE_ASSET).into_boxed_str())
        };
    }
    const CUR: Ver = (0, 1, 0);
    const NOTES_RAW: &str = r"## Changes\n- x";
    fn bidi_raw() -> String {
        format!("{}u202e", char::from(92u8))
    }

    fn bad(json: &str) -> UpdateError {
        parse_release(json).unwrap_err()
    }
    fn mal(json: &str) {
        assert!(matches!(bad(json), UpdateError::Malformed(_)), "{:?}", bad(json));
    }

    #[test]
    fn newer_parses_and_is_offered() {
        let r = parse_release(fx!("newer")).unwrap();
        assert_eq!((r.tag.as_str(), r.version), ("v0.2.0", (0, 2, 0)));
        assert!(r.notes.starts_with("## Changes"));
        assert_eq!(r.html_url, "https://github.com/o/r/releases/tag/v0.2.0");
        assert_eq!(r.assets.len(), 3);
        assert!(r.assets[0].digest.is_some() && r.assets[1].digest.is_none());
        let (e, s) = pick_assets(&r).unwrap();
        assert_eq!((e.name.as_str(), s.name.as_str()), (EXE_ASSET, SIG_ASSET));
        assert_eq!(e.url, format!("https://github.com/o/r/releases/download/v0.2.0/{EXE_ASSET}"));
        assert!(offer(r, CUR).is_some());
    }

    #[test]
    fn same_and_older_not_offered() {
        for j in [fx!("same"), fx!("older")] {
            assert!(offer(parse_release(j).unwrap(), CUR).is_none());
        }
    }

    #[test]
    fn draft_and_prerelease_rejected() {
        assert_eq!(bad(fx!("draft")), UpdateError::NoRelease);
        assert_eq!(bad(fx!("prerelease")), UpdateError::NoRelease);
    }

    #[test]
    fn offer_guards_draft_prerelease_on_its_own() {
        let mut r = parse_release(fx!("newer")).unwrap();
        assert!(offer(r.clone(), CUR).is_some());
        r.prerelease = true;
        assert!(offer(r.clone(), CUR).is_none());
        r.prerelease = false;
        r.draft = true;
        assert!(offer(r, CUR).is_none());
    }

    #[test]
    fn asset_problems() {
        assert_eq!(bad(fx!("oversize")), UpdateError::TooLarge);
        for j in [fx!("missing_exe"), fx!("wrong_name"), fx!("wrong_case")] {
            assert_eq!(bad(j), UpdateError::NoAsset);
        }
        mal(fx!("duplicate_exe"));
        assert_eq!(bad(fx!("bad_digest")), UpdateError::BadDigest);
        assert!(matches!(bad(fx!("evil_host")), UpdateError::BadHost(_)));
        assert!(matches!(bad(fx!("http_url")), UpdateError::BadHost(_)));
        mal(fx!("size_string"));
    }

    #[test]
    fn missing_sig_and_oversize_sig() {
        let s = fx!("newer");
        let no_sig = s.replace(SIG_ASSET, "other.minisig");
        assert_eq!(bad(&no_sig), UpdateError::NoAsset);
        let big = s.replace("\"size\":330", "\"size\":4097");
        assert_eq!(bad(&big), UpdateError::TooLarge);
        let edge = s.replace("\"size\":330", "\"size\":4096").replace("9000000", "536870912");
        assert!(parse_release(&edge).is_ok(), "caps are inclusive");
        let over = s.replace("9000000", "536870913");
        assert_eq!(bad(&over), UpdateError::TooLarge);
    }

    #[test]
    fn bad_tags_malformed_json_and_nulls() {
        mal(fx!("bad_tag_short"));
        mal(fx!("bad_tag_beta"));
        mal(fx!("malformed"));
        mal(fx!("null_fields"));
        mal("");
        mal("[]");
        mal("{}");
        let r = parse_release(fx!("null_digest")).unwrap();
        assert_eq!(r.assets[0].digest, None);
        assert_eq!(parse_release(fx!("null_body")).unwrap().notes, "");
    }

    #[test]
    fn unknown_fields_and_extra_assets_ignored() {
        let s = fx!("newer").replace("\"mentions_count\":3", "\"zzz\":{\"a\":[1,2]},\"mentions_count\":3");
        assert!(parse_release(&s).is_ok());
        let extra = fx!("newer").replace(
            "\"assets\":[",
            "\"assets\":[{\"name\":\"junk.txt\",\"size\":\"x\",\"browser_download_url\":5},",
        );
        assert_eq!(parse_release(&extra).unwrap().assets.len(), 3);
    }

    #[test]
    fn digest_must_be_strict() {
        let h = "a".repeat(64);
        for d in [
            format!("SHA256:{h}"),
            format!("sha256:{}", &h[..63]),
            format!("sha256:{h}0"),
            format!("sha256:{}g", &h[..63]),
            format!("md5:{h}"),
            h.clone(),
            String::new(),
        ] {
            let s = fx!("newer").replace(&format!("sha256:{h}"), &d);
            assert_eq!(bad(&s), UpdateError::BadDigest, "{d:?}");
        }
        let s = fx!("newer").replace(&format!("sha256:{h}"), &format!("sha256:{}", h.to_uppercase()));
        assert!(parse_release(&s).is_ok());
        let s = fx!("newer").replace(&format!("\"sha256:{h}\""), "5");
        assert_eq!(bad(&s), UpdateError::BadDigest);
    }

    #[test]
    fn html_url_must_be_github_https() {
        let gone = fx!("newer").replace("\"html_url\"", "\"x_url\"");
        mal(&gone);
        let s = fx!("newer").replace("https://github.com/o/r/releases/tag", "https://evil.example/o/r/releases/tag");
        assert!(matches!(bad(&s), UpdateError::BadHost(_)));
    }

    #[test]
    fn notes_sanitised_and_capped() {
        let n = parse_release(fx!("bidi_notes")).unwrap().notes;
        assert_eq!(n, "xevil bell\nline2 é中");
        let long = fx!("newer").replace(NOTES_RAW, &"é".repeat(2500));
        let n = parse_release(&long).unwrap().notes;
        assert_eq!(n.chars().count(), 2000);
        let long = fx!("newer").replace(NOTES_RAW, &format!("{}{}", bidi_raw(), "a".repeat(2000)));
        assert_eq!(parse_release(&long).unwrap().notes, "a".repeat(2000), "strip before cap");
    }

    #[test]
    fn size_cap_before_parse() {
        let pad = " ".repeat(1 << 20);
        let s = format!("{}{pad}", fx!("newer"));
        assert_eq!(bad(&s), UpdateError::TooLarge);
        let ok = format!("{}{}", fx!("newer"), " ".repeat((1 << 20) - fx!("newer").len()));
        assert_eq!(ok.len(), 1 << 20);
        assert!(parse_release(&ok).is_ok(), "exactly the cap parses");
        // would fail as Malformed if parsed; TooLarge proves the length check ran first
        assert_eq!(bad(&"{".repeat((1 << 20) + 1)), UpdateError::TooLarge);
    }

    #[test]
    fn depth_bomb_is_malformed_not_a_crash() {
        let n = 100_000;
        mal(&format!("{}{}", "[".repeat(n), "]".repeat(n)));
        let nested = format!("{}1{}", "{\"a\":".repeat(n), "}".repeat(n));
        let s = fx!("newer");
        let in_assets = s.replace("\"assets\":[", &format!("\"assets\":[{nested},"));
        mal(&in_assets);
        let in_unknown = s.replace("\"reactions\":{", &format!("\"reactions\":{nested},\"x\":{{"));
        assert!(parse_release(&in_unknown).is_ok(), "serde_json skips unknown values iteratively");
    }

    #[test]
    fn rate_limit_body_is_not_a_release() {
        mal(fx!("rate_limit_403"));
    }

    #[test]
    fn pick_assets_enforces_caps_itself() {
        let mut r = parse_release(fx!("newer")).unwrap();
        r.assets[0].size = MAX_EXE + 1;
        assert_eq!(pick_assets(&r).unwrap_err(), UpdateError::TooLarge);
        r.assets[0].size = 1;
        r.assets[1].size = MAX_SIG + 1;
        assert_eq!(pick_assets(&r).unwrap_err(), UpdateError::TooLarge);
        r.assets.remove(1);
        assert_eq!(pick_assets(&r).unwrap_err(), UpdateError::NoAsset);
    }

    #[test]
    fn caps_match_constants() {
        assert_eq!((MAX_EXE, MAX_SIG), (536_870_912, 4096));
    }

    #[test]
    fn a_250_mib_program_asset_is_accepted() {
        let sized = |n: u64| fx!("newer").replace("9000000", &n.to_string());
        assert_eq!(pick_assets(&parse_release(&sized(262_144_000)).unwrap()).unwrap().0.size, 262_144_000);
        assert_eq!(bad(&sized(MAX_EXE + 1)), UpdateError::TooLarge);
    }

    #[test]
    fn asset_names_match_the_platform_package() {
        let exe = if cfg!(target_os = "linux") { "recorder-rs-x86_64.AppImage" } else { "recorder-rs.exe" };
        assert_eq!((EXE_ASSET, SIG_ASSET), (exe, format!("{exe}.minisig").as_str()));
    }
}
