//! Steam: root from the registry, libraries from `libraryfolders.vdf`, games from `appmanifest_<id>.acf`.
use super::sys::{Hive, Sys};
use super::{dataset::Dataset, display_title, safe_dir, steam_appid, vdf, Game, GameKey, Source};
use std::path::{Path, PathBuf};

pub const MAX_LIBRARIES: usize = 64;
pub const MAX_MANIFESTS: usize = 5000;

pub fn steam_root(sys: &dyn Sys) -> Option<PathBuf> {
    sys.reg(Hive::CurrentUser, r"Software\Valve\Steam", "SteamPath")
        .and_then(|p| safe_dir(&p))
        .or_else(|| sys.reg(Hive::LocalMachine, r"SOFTWARE\WOW6432Node\Valve\Steam", "InstallPath").and_then(|p| safe_dir(&p)))
}

/// `libraryfolders/<n>/path` (current format) or `libraryfolders/<n> "<path>"` (old format); numeric keys only,
/// invalid paths skipped, at most `MAX_LIBRARIES`.
pub fn libraries(vdf_text: &str) -> Vec<PathBuf> {
    let Ok(root) = vdf::parse(vdf_text) else { return Vec::new() };
    let Some(vdf::Node::Map(entries)) = root.get("libraryfolders") else { return Vec::new() };
    entries
        .iter()
        .filter(|(k, _)| !k.is_empty() && k.bytes().all(|b| b.is_ascii_digit()))
        .filter_map(|(_, n)| match n {
            vdf::Node::Str(p) => safe_dir(p),
            m => m.str("path").and_then(safe_dir),
        })
        .take(MAX_LIBRARIES)
        .collect()
}

fn installdir_ok(s: &str) -> bool {
    !s.is_empty() && s != "." && s != ".." && !s.contains(['\\', '/', ':'])
}

/// None unless the manifest is a sane, installed (`StateFlags & 4`), non-ignored game.
pub fn from_manifest(text: &str, lib: &Path, ds: &Dataset) -> Option<Game> {
    let root = vdf::parse(text).ok()?;
    let st = root.get("AppState")?;
    let id = st.str("appid")?;
    let appid = steam_appid(id)?;
    let flags: u64 = st.str("StateFlags")?.parse().ok()?;
    if flags & 4 == 0 || ds.steam_ignore.contains(&appid) {
        return None;
    }
    let name = st.str("name")?;
    if ds.steam_ignore_prefix.iter().any(|p| name.starts_with(p.as_str())) {
        return None;
    }
    let dir = st.str("installdir")?;
    if !installdir_ok(dir) {
        return None;
    }
    let install_dir = safe_dir(&format!("{}\\steamapps\\common\\{dir}", lib.to_string_lossy()))?;
    Some(Game {
        key: GameKey { source: Source::Steam, id: id.to_string() },
        title: display_title(name),
        install_dir,
        exe_names: Vec::new(),
        last_played: st.str("LastPlayed").and_then(|s| s.parse().ok()).filter(|n: &i64| *n > 0).unwrap_or(0),
        epic: None,
        art_poster: None,
        art_hero: None,
    })
}

pub fn discover(sys: &dyn Sys, ds: &Dataset) -> Vec<Game> {
    let Some(root) = steam_root(sys) else { return Vec::new() };
    let mut libs = vec![root.clone()];
    let list = sys.read(&root.join("steamapps").join("libraryfolders.vdf"), vdf::MAX_BYTES as u64);
    if let Some(text) = list.and_then(|b| String::from_utf8(b).ok()) {
        for l in libraries(&text) {
            if !libs.iter().any(|x| x.to_string_lossy().eq_ignore_ascii_case(&l.to_string_lossy())) {
                libs.push(l);
            }
        }
    }
    libs.truncate(MAX_LIBRARIES);
    let mut out: Vec<Game> = Vec::new();
    for lib in libs {
        let apps = lib.join("steamapps");
        let names = sys.list(&apps).into_iter().filter(|(n, is_dir)| {
            let l = n.to_ascii_lowercase();
            !is_dir && l.strip_prefix("appmanifest_").and_then(|r| r.strip_suffix(".acf")).is_some_and(|id| steam_appid(id).is_some())
        });
        for (name, _) in names.take(MAX_MANIFESTS) {
            let Some(text) = sys.read(&apps.join(&name), vdf::MAX_BYTES as u64).and_then(|b| String::from_utf8(b).ok()) else { continue };
            let Some(g) = from_manifest(&text, &lib, ds) else { continue };
            // the file name and the content must agree on the app id
            let file_id = &name[12..name.len() - 4];
            if g.key.id == file_id && !out.iter().any(|o| o.key == g.key) {
                out.push(g);
            }
        }
    }
    out
}
