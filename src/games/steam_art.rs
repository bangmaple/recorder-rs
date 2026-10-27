//! Steam store `GetItems` request and response. The response is untrusted: every asset path is rebuilt from
//! validated pieces, never used as given.
use super::net::MAX_JSON;
use serde_json::{json, Value};

pub const BATCH: usize = 50;
const ASSET_ROOT: &str = "https://shared.akamai.steamstatic.com/store_item_assets/";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assets {
    pub appid: u32,
    pub poster: Option<String>,
    pub hero: Option<String>,
}

fn encode(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

/// The request carries app ids only: never a path, a title, a user or a PC name.
pub fn get_items_url(ids: &[u32], country: Option<&str>) -> String {
    assert!(ids.len() <= BATCH, "batch of at most {BATCH} ids");
    let mut context = json!({ "language": "english" });
    if let Some(c) = country {
        context["country_code"] = json!(c);
    }
    let input = json!({
        "ids": ids.iter().map(|&i| json!({ "appid": i })).collect::<Vec<_>>(),
        "context": context,
        "data_request": { "include_assets": true },
    });
    format!("https://api.steampowered.com/IStoreBrowseService/GetItems/v1/?input_json={}", encode(&input.to_string()))
}

/// `format` must be `steam/apps/<appid>/${FILENAME}` with an optional `?t=<digits>`; `file` a plain relative name.
pub fn asset_url(appid: u32, format: &str, file: &str) -> Option<String> {
    let tail = format.strip_prefix(&format!("steam/apps/{appid}/${{FILENAME}}"))?;
    if !(tail.is_empty() || tail.strip_prefix("?t=").is_some_and(|t| (1..=20).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_digit()))) {
        return None;
    }
    let ok = (1..=200).contains(&file.len())
        && file.bytes().all(|b| b.is_ascii_alphanumeric() || b"_./-".contains(&b))
        && !file.contains("..")
        && !file.starts_with('/')
        && !file.contains("//");
    ok.then(|| format!("{ASSET_ROOT}steam/apps/{appid}/{file}{tail}"))
}

pub fn legacy_poster_url(appid: u32) -> String {
    format!("{ASSET_ROOT}steam/apps/{appid}/library_600x900_2x.jpg")
}

pub fn parse_get_items(body: &[u8]) -> Result<Vec<Assets>, String> {
    if body.len() as u64 > MAX_JSON {
        return Err("response too large".into());
    }
    let v: Value = serde_json::from_slice(body).map_err(|e| format!("bad json: {e}"))?;
    let items = v.pointer("/response/store_items").and_then(Value::as_array).ok_or("no store_items")?;
    let mut out = Vec::new();
    for it in items {
        let Some(appid) = it.get("appid").and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok()).filter(|&n| n != 0) else { continue };
        let a = it.get("assets");
        let fmt = a.and_then(|a| a.get("asset_url_format")).and_then(Value::as_str);
        let pick = |keys: &[&str]| {
            let (fmt, a) = (fmt?, a?);
            keys.iter().find_map(|k| asset_url(appid, fmt, a.get(*k)?.as_str()?))
        };
        out.push(Assets { appid, poster: pick(&["library_capsule", "library_capsule_2x"]), hero: pick(&["library_hero"]) });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(n: &str) -> Vec<u8> {
        std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/games/steam/").to_string() + n).unwrap()
    }

    fn decode(s: &str) -> String {
        let b = s.as_bytes();
        let (mut out, mut i) = (Vec::new(), 0);
        while i < b.len() {
            if b[i] == b'%' {
                out.push(u8::from_str_radix(&s[i + 1..i + 3], 16).unwrap());
                i += 3;
            } else {
                out.push(b[i]);
                i += 1;
            }
        }
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn get_items_url_pins_json_and_encoding() {
        let u = get_items_url(&[620, 70], None);
        let q = u.strip_prefix("https://api.steampowered.com/IStoreBrowseService/GetItems/v1/?input_json=").unwrap();
        assert!(q.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._~%".contains(&b)), "{q}");
        let v: Value = serde_json::from_str(&decode(q)).unwrap();
        assert_eq!(v, json!({"ids":[{"appid":620},{"appid":70}],"context":{"language":"english"},"data_request":{"include_assets":true}}));
        let v: Value = serde_json::from_str(&decode(get_items_url(&[1], Some("US")).split('=').nth(1).unwrap())).unwrap();
        assert_eq!(v["context"], json!({"language":"english","country_code":"US"}));
    }

    #[test]
    #[should_panic(expected = "batch")]
    fn get_items_url_refuses_more_than_a_batch() {
        get_items_url(&vec![1; BATCH + 1], None);
    }

    #[test]
    fn parse_get_items_fixture_620_70() {
        let a = parse_get_items(&fixture("getitems_620_70.json")).unwrap();
        assert_eq!(a.len(), 2);
        assert_eq!(a[0].poster.as_deref(), Some("https://shared.akamai.steamstatic.com/store_item_assets/steam/apps/620/library_600x900.jpg?t=1700000000"));
        assert_eq!(a[0].hero.as_deref(), Some("https://shared.akamai.steamstatic.com/store_item_assets/steam/apps/620/library_hero.jpg?t=1700000000"));
        assert_eq!(a[1].poster.as_deref(), Some("https://shared.akamai.steamstatic.com/store_item_assets/steam/apps/70/library_600x900_2x.jpg?t=1700000001"));
        assert_eq!(a[1].hero, None);
    }

    #[test]
    fn restricted_ids_have_no_assets() {
        let a = parse_get_items(&fixture("getitems_restricted.json")).unwrap();
        assert_eq!((a[1].appid, a[1].poster.clone(), a[1].hero.clone()), (70, None, None));
        assert!(a[0].poster.is_some());
    }

    #[test]
    fn asset_format_for_other_appid_is_rejected() {
        assert!(asset_url(620, "steam/apps/620/${FILENAME}?t=1", "a.jpg").is_some());
        assert!(asset_url(620, "steam/apps/70/${FILENAME}", "a.jpg").is_none());
        assert!(asset_url(620, "steam/apps/6200/${FILENAME}", "a.jpg").is_none());
        assert!(asset_url(620, "steam/apps/620/${FILENAME}?t=x", "a.jpg").is_none());
        assert!(asset_url(620, "steam/apps/620/${FILENAME}?t=1&u=evil", "a.jpg").is_none());
        assert!(asset_url(620, "../steam/apps/620/${FILENAME}", "a.jpg").is_none());
    }

    #[test]
    fn asset_file_with_dotdot_or_slash_is_rejected() {
        let f = "steam/apps/620/${FILENAME}";
        for bad in ["../a.jpg", "a/../b.jpg", "/a.jpg", "a//b.jpg", "a b.jpg", "a\\b.jpg", "a?x=1", "", &"x".repeat(201)] {
            assert!(asset_url(620, f, bad).is_none(), "{bad}");
        }
        assert_eq!(asset_url(620, f, "sub/a_1-2.jpg").as_deref(), Some("https://shared.akamai.steamstatic.com/store_item_assets/steam/apps/620/sub/a_1-2.jpg"));
    }

    #[test]
    fn parse_rejects_oversize_and_garbage() {
        assert!(parse_get_items(&fixture("getitems_bad.json")).is_err());
        assert!(parse_get_items(b"{}").is_err());
        assert!(parse_get_items(&vec![b' '; MAX_JSON as usize + 1]).is_err());
    }

    #[test]
    fn legacy_url_pin() {
        assert_eq!(legacy_poster_url(620), "https://shared.akamai.steamstatic.com/store_item_assets/steam/apps/620/library_600x900_2x.jpg");
    }
}
