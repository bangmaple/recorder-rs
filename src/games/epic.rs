//! Epic: `%ProgramData%\Epic\EpicGamesLauncher\Data\Manifests\*.item` (JSON, one per install).
use super::sys::Sys;
use super::{dataset::Dataset, display_title, epic_id_ok, safe_dir, EpicIds, Game, GameKey, Source};
use serde::Deserialize;

pub const MAX_ITEM: u64 = 1 << 20;
pub const MAX_ITEMS: usize = 5000;

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Item {
    display_name: Option<String>,
    app_name: Option<String>,
    install_location: Option<String>,
    catalog_namespace: Option<String>,
    catalog_item_id: Option<String>,
    #[serde(default, rename = "bIsIncompleteInstall")]
    incomplete: bool,
}

/// None for anything incomplete, ignored, missing a key, or carrying an id or path that fails validation.
pub fn from_item(bytes: &[u8], ds: &Dataset) -> Option<Game> {
    if bytes.len() as u64 > MAX_ITEM {
        return None;
    }
    let it: Item = serde_json::from_slice(bytes).ok()?;
    if it.incomplete {
        return None;
    }
    let ids = EpicIds { namespace: it.catalog_namespace?, catalog_item_id: it.catalog_item_id?, app_name: it.app_name? };
    if !(epic_id_ok(&ids.namespace) && epic_id_ok(&ids.catalog_item_id) && epic_id_ok(&ids.app_name)) {
        return None;
    }
    if ds.epic_ignore_prefix.iter().any(|p| ids.app_name.starts_with(p.as_str())) {
        return None;
    }
    let install_dir = safe_dir(&it.install_location?)?;
    Some(Game {
        key: GameKey { source: Source::Epic, id: ids.app_name.clone() },
        title: display_title(&it.display_name.unwrap_or_default()),
        install_dir,
        exe_names: Vec::new(),
        last_played: 0,
        epic: Some(ids),
        art_poster: None,
        art_hero: None,
    })
}

pub fn discover(sys: &dyn Sys, ds: &Dataset) -> Vec<Game> {
    let Some(pd) = sys.env("ProgramData").and_then(|p| safe_dir(&p)) else { return Vec::new() };
    let dir = pd.join("Epic").join("EpicGamesLauncher").join("Data").join("Manifests");
    let mut out: Vec<Game> = Vec::new();
    let items = sys.list(&dir).into_iter().filter(|(n, d)| !d && n.to_ascii_lowercase().ends_with(".item"));
    for (name, _) in items.take(MAX_ITEMS) {
        let Some(g) = sys.read(&dir.join(&name), MAX_ITEM).and_then(|b| from_item(&b, ds)) else { continue };
        if !out.iter().any(|o| o.key == g.key) {
            out.push(g);
        }
    }
    out
}
